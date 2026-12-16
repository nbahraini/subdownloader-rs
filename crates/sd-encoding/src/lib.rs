//! Encoding detection and conversion for subtitle/text files.
//!
//! Detection layers, in order: byte-order marks, UTF-16/32 NUL-pattern
//! heuristics, pure ASCII, strict UTF-8 (with double-encoding / mojibake
//! detection), then candidate scoring: the bytes are decoded with each
//! plausible legacy encoding and the resulting text is scored by script
//! letter frequencies and plausibility, with a bonus for the encoding
//! `chardetng` guesses.
//!
//! Canonical encoding names are lower-case WHATWG names (`windows-1256`,
//! `iso-8859-6`, `shift_jis`, `euc-kr`, `gbk`, `big5`, `utf-8`, ...), plus
//! `ascii`, `iso-8859-1` (true Latin-1, distinct from `windows-1252`), and
//! `utf-16le`/`utf-16be`/`utf-32le`/`utf-32be` which are encoded/decoded
//! here rather than through `encoding_rs`.
//!
//! Note on Persian: windows-1256 has no U+06CC (ی); Persian text in that
//! codepage uses U+064A (ي), while ک (U+06A9, 0x98), گ چ پ ژ and ZWNJ
//! (0x9D) do exist. When encoding to windows-1256 / iso-8859-6, ی is
//! folded to ي (and ک to ك for iso-8859-6) instead of being reported as
//! unmappable loss; this is the standard folding real converters apply.

use std::collections::HashMap;

/// One supported encoding.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct EncodingInfo {
    /// Canonical lower-case name, e.g. `windows-1256`.
    pub name: String,
    /// Windows codepage number where one is known (1256, 65001, ...).
    pub codepage: Option<u32>,
    /// Whether text can be encoded into this encoding.
    pub can_encode: bool,
}

/// Result of [`detect`].
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Detection {
    /// Canonical encoding name.
    pub encoding: String,
    /// 0..=100.
    pub confidence: u8,
    /// Runner-up encodings with their confidences (best first, at most 4).
    pub alternatives: Vec<(String, u8)>,
    /// Human-readable explanation of how the decision was reached.
    pub reason: String,
    /// True when the bytes are valid UTF-8 whose text is itself
    /// double-encoded UTF-8 (mojibake) that [`fix_mojibake`] can repair.
    pub mojibake: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, serde::Serialize, serde::Deserialize)]
pub enum LineEndings {
    #[default]
    Keep,
    Crlf,
    Lf,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, serde::Serialize, serde::Deserialize)]
pub enum UnmappablePolicy {
    /// Replace each unmappable character with `?`.
    #[default]
    ReplaceQuestion,
    /// Replace each unmappable character with an HTML entity `&#N;`.
    HtmlEntity,
    /// Drop unmappable characters.
    Skip,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, serde::Serialize, serde::Deserialize)]
pub struct ConvertOptions {
    /// Emit a byte-order mark (UTF-8/16/32 targets only).
    pub bom: bool,
    pub line_endings: LineEndings,
    pub unmappable: UnmappablePolicy,
}

impl Default for ConvertOptions {
    fn default() -> Self {
        ConvertOptions {
            bom: false,
            line_endings: LineEndings::Keep,
            unmappable: UnmappablePolicy::ReplaceQuestion,
        }
    }
}

/// Result of [`encode`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Encoded {
    pub bytes: Vec<u8>,
    /// Number of character occurrences that could not be represented.
    pub loss_count: usize,
    /// Distinct unmappable characters, first-seen order (capped at 32).
    pub loss_examples: Vec<char>,
}

/// Result of [`convert_bytes`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conversion {
    pub bytes: Vec<u8>,
    pub detection: Detection,
    /// Canonical name of the encoding the input was decoded as.
    pub source_encoding: String,
    pub loss_count: usize,
    pub loss_examples: Vec<char>,
}

// ---------------------------------------------------------------------------
// Encoding table
// ---------------------------------------------------------------------------

struct Entry {
    name: &'static str,
    codepage: Option<u32>,
    can_encode: bool,
}

const fn e(name: &'static str, codepage: u32) -> Entry {
    Entry {
        name,
        codepage: Some(codepage),
        can_encode: true,
    }
}

/// WHATWG / encoding_rs set, plus ascii, true iso-8859-1 and utf-32.
static ENTRIES: &[Entry] = &[
    e("ascii", 20127),
    e("big5", 950),
    e("euc-jp", 51932),
    e("euc-kr", 949),
    e("gb18030", 54936),
    e("gbk", 936),
    e("ibm866", 866),
    e("iso-2022-jp", 50220),
    e("iso-8859-1", 28591),
    e("iso-8859-2", 28592),
    e("iso-8859-3", 28593),
    e("iso-8859-4", 28594),
    e("iso-8859-5", 28595),
    e("iso-8859-6", 28596),
    e("iso-8859-7", 28597),
    e("iso-8859-8", 28598),
    e("iso-8859-8-i", 38598),
    e("iso-8859-10", 28600),
    e("iso-8859-13", 28603),
    e("iso-8859-14", 28604),
    e("iso-8859-15", 28605),
    e("iso-8859-16", 28606),
    e("koi8-r", 20866),
    e("koi8-u", 21866),
    e("macintosh", 10000),
    e("shift_jis", 932),
    e("utf-8", 65001),
    e("utf-16le", 1200),
    e("utf-16be", 1201),
    e("utf-32le", 12000),
    e("utf-32be", 12001),
    e("windows-874", 874),
    e("windows-1250", 1250),
    e("windows-1251", 1251),
    e("windows-1252", 1252),
    e("windows-1253", 1253),
    e("windows-1254", 1254),
    e("windows-1255", 1255),
    e("windows-1256", 1256),
    e("windows-1257", 1257),
    e("windows-1258", 1258),
    e("x-mac-cyrillic", 10007),
    Entry {
        name: "x-user-defined",
        codepage: None,
        can_encode: true,
    },
];

fn entry_info(en: &Entry) -> EncodingInfo {
    EncodingInfo {
        name: en.name.to_string(),
        codepage: en.codepage,
        can_encode: en.can_encode,
    }
}

/// All supported encodings, sorted by codepage (unknown codepage last),
/// then by name.
pub fn all_encodings() -> Vec<EncodingInfo> {
    let mut v: Vec<EncodingInfo> = ENTRIES.iter().map(entry_info).collect();
    v.sort_by(|a, b| match (a.codepage, b.codepage) {
        (Some(x), Some(y)) => x.cmp(&y).then_with(|| a.name.cmp(&b.name)),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => a.name.cmp(&b.name),
    });
    v
}

fn canonical(name: &str) -> Option<&'static str> {
    ENTRIES.iter().find(|en| en.name == name).map(|en| en.name)
}

/// Look up an encoding by name or alias. Case-, underscore- and
/// hyphen-insensitive: `cp1256`, `windows1256`, `WINDOWS_1256` all resolve
/// to `windows-1256`; `utf8` to `utf-8`; `unicode` to `utf-16le`;
/// `ansi` to `windows-1252`; `latin1` to `iso-8859-1`; `sjis` to
/// `shift_jis`, and so on.
pub fn encoding_by_name(name: &str) -> Option<EncodingInfo> {
    resolve(name).map(|c| entry_info(ENTRIES.iter().find(|en| en.name == c).unwrap()))
}

/// Resolve any accepted name/alias to the canonical name.
fn resolve(name: &str) -> Option<&'static str> {
    let key: String = name
        .trim()
        .to_ascii_lowercase()
        .chars()
        .filter(|c| !c.is_whitespace())
        .map(|c| if c == '_' { '-' } else { c })
        .collect();
    if let Some(c) = canonical(&key) {
        return Some(c);
    }
    // Hyphen-insensitive match against canonical names (utf8, iso8859-6,
    // windows1256, eucjp, shiftjis, koi8r, ...).
    let squashed: String = key.chars().filter(|c| *c != '-').collect();
    for en in ENTRIES {
        if en.name.replace(['-', '_'], "") == squashed {
            return Some(en.name);
        }
    }
    let alias = match key.as_str() {
        "unicode" | "utf-16" | "utf16" | "ucs-2" | "ucs2" => "utf-16le",
        "unicodefeff" => "utf-16le",
        "unicodefffe" => "utf-16be",
        "utf-32" | "utf32" | "ucs-4" | "ucs4" => "utf-32le",
        "ansi" | "cp-1252" | "ms-ansi" => "windows-1252",
        "latin1" | "latin-1" | "iso8859" | "iso-8859" | "l1" => "iso-8859-1",
        "latin2" | "latin-2" | "l2" => "iso-8859-2",
        "latin5" | "latin-5" | "iso-8859-9" => "windows-1254",
        "iso-8859-11" | "tis-620" | "thai" => "windows-874",
        "sjis" | "s-jis" | "shift-jis" | "ms932" | "cp932" | "windows-932" | "csshiftjis"
        | "mskanji" => "shift_jis",
        "cp936" | "ms936" | "windows-936" | "gb2312" | "gb-2312" | "euc-cn" | "chinese"
        | "csgb2312" => "gbk",
        "cp949" | "ms949" | "windows-949" | "ks-c-5601" | "ksc5601" | "ksc-5601" | "korean"
        | "csksc56011987" => "euc-kr",
        "cp950" | "ms950" | "windows-950" | "big5-hkscs" | "cn-big5" => "big5",
        "cp866" | "866" | "csibm866" => "ibm866",
        "us-ascii" | "iso646-us" | "iso-ir-6" | "ansi-x3.4-1968" => "ascii",
        "arabic" | "iso88596" | "csiso88596e" => "iso-8859-6",
        "hebrew" => "iso-8859-8",
        "greek" => "iso-8859-7",
        "cyrillic" => "iso-8859-5",
        "mac" | "csmacintosh" | "x-mac" => "macintosh",
        "koi8" | "cskoi8r" => "koi8-r",
        "eucjp" | "cseucpkdfmtjapanese" => "euc-jp",
        _ => "",
    };
    if !alias.is_empty() {
        return canonical(alias);
    }
    // cpNNNN / windowsNNNN / winNNNN / msNNNN codepage forms.
    for prefix in [
        "cp-", "cp", "windows-", "windows", "win-", "win", "ms-", "ms",
    ] {
        if let Some(rest) = key.strip_prefix(prefix) {
            if let Ok(n) = rest.parse::<u32>() {
                if let Some(en) = ENTRIES.iter().find(|en| en.codepage == Some(n)) {
                    return Some(en.name);
                }
            }
        }
    }
    // Fall back to WHATWG labels known to encoding_rs.
    if let Some(enc) = encoding_rs::Encoding::for_label(key.as_bytes()) {
        return canonical(&enc.name().to_ascii_lowercase().replace('_', "-"))
            .or_else(|| canonical(&enc.name().to_ascii_lowercase()));
    }
    None
}

/// The encoding_rs handle for a canonical name, when it has one.
fn rs_encoding(canonical_name: &str) -> Option<&'static encoding_rs::Encoding> {
    use encoding_rs::*;
    Some(match canonical_name {
        "big5" => BIG5,
        "euc-jp" => EUC_JP,
        "euc-kr" => EUC_KR,
        "gb18030" => GB18030,
        "gbk" => GBK,
        "ibm866" => IBM866,
        "iso-2022-jp" => ISO_2022_JP,
        "iso-8859-2" => ISO_8859_2,
        "iso-8859-3" => ISO_8859_3,
        "iso-8859-4" => ISO_8859_4,
        "iso-8859-5" => ISO_8859_5,
        "iso-8859-6" => ISO_8859_6,
        "iso-8859-7" => ISO_8859_7,
        "iso-8859-8" => ISO_8859_8,
        "iso-8859-8-i" => ISO_8859_8_I,
        "iso-8859-10" => ISO_8859_10,
        "iso-8859-13" => ISO_8859_13,
        "iso-8859-14" => ISO_8859_14,
        "iso-8859-15" => ISO_8859_15,
        "iso-8859-16" => ISO_8859_16,
        "koi8-r" => KOI8_R,
        "koi8-u" => KOI8_U,
        "macintosh" => MACINTOSH,
        "shift_jis" => SHIFT_JIS,
        "utf-8" => UTF_8,
        "windows-874" => WINDOWS_874,
        "windows-1250" => WINDOWS_1250,
        "windows-1251" => WINDOWS_1251,
        "windows-1252" => WINDOWS_1252,
        "windows-1253" => WINDOWS_1253,
        "windows-1254" => WINDOWS_1254,
        "windows-1255" => WINDOWS_1255,
        "windows-1256" => WINDOWS_1256,
        "windows-1257" => WINDOWS_1257,
        "windows-1258" => WINDOWS_1258,
        "x-mac-cyrillic" => X_MAC_CYRILLIC,
        "x-user-defined" => X_USER_DEFINED,
        _ => return None,
    })
}

// ---------------------------------------------------------------------------
// Decode / encode
// ---------------------------------------------------------------------------

fn bom_for(canonical_name: &str) -> &'static [u8] {
    match canonical_name {
        "utf-8" => &[0xEF, 0xBB, 0xBF],
        "utf-16le" => &[0xFF, 0xFE],
        "utf-16be" => &[0xFE, 0xFF],
        "utf-32le" => &[0xFF, 0xFE, 0x00, 0x00],
        "utf-32be" => &[0x00, 0x00, 0xFE, 0xFF],
        _ => &[],
    }
}

/// Decode `bytes` as `encoding` (any accepted name/alias). Returns the text
/// with a matching byte-order mark stripped, and whether any bytes were
/// invalid / unrepresentable (replaced with U+FFFD).
pub fn decode(bytes: &[u8], encoding: &str) -> Result<(String, bool), String> {
    let name = resolve(encoding).ok_or_else(|| format!("unknown encoding: {encoding}"))?;
    let bom = bom_for(name);
    let bytes = if !bom.is_empty() && bytes.starts_with(bom) {
        &bytes[bom.len()..]
    } else {
        bytes
    };
    Ok(decode_canonical(bytes, name))
}

fn decode_canonical(bytes: &[u8], name: &str) -> (String, bool) {
    match name {
        "ascii" => {
            let mut had_errors = false;
            let text: String = bytes
                .iter()
                .map(|&b| {
                    if b < 0x80 {
                        b as char
                    } else {
                        had_errors = true;
                        '\u{FFFD}'
                    }
                })
                .collect();
            (text, had_errors)
        }
        // True Latin-1: byte value == code point (0x80..=0x9F are C1
        // controls, unlike windows-1252 punctuation).
        "iso-8859-1" => (bytes.iter().map(|&b| b as char).collect(), false),
        "utf-8" => match std::str::from_utf8(bytes) {
            Ok(s) => (s.to_string(), false),
            Err(_) => (String::from_utf8_lossy(bytes).into_owned(), true),
        },
        "utf-16le" | "utf-16be" => decode_utf16(bytes, name == "utf-16be"),
        "utf-32le" | "utf-32be" => decode_utf32(bytes, name == "utf-32be"),
        _ => {
            let enc = rs_encoding(name).expect("canonical legacy encoding");
            let (cow, had_errors) = enc.decode_without_bom_handling(bytes);
            (cow.into_owned(), had_errors)
        }
    }
}

fn decode_utf16(bytes: &[u8], be: bool) -> (String, bool) {
    let mut had_errors = bytes.len() % 2 != 0;
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|c| {
            if be {
                u16::from_be_bytes([c[0], c[1]])
            } else {
                u16::from_le_bytes([c[0], c[1]])
            }
        })
        .collect();
    let mut text = String::with_capacity(units.len());
    for r in char::decode_utf16(units) {
        match r {
            Ok(c) => text.push(c),
            Err(_) => {
                had_errors = true;
                text.push('\u{FFFD}');
            }
        }
    }
    if bytes.len() % 2 != 0 {
        text.push('\u{FFFD}');
    }
    (text, had_errors)
}

fn decode_utf32(bytes: &[u8], be: bool) -> (String, bool) {
    let mut had_errors = bytes.len() % 4 != 0;
    let mut text = String::with_capacity(bytes.len() / 4);
    for c in bytes.chunks_exact(4) {
        let v = if be {
            u32::from_be_bytes([c[0], c[1], c[2], c[3]])
        } else {
            u32::from_le_bytes([c[0], c[1], c[2], c[3]])
        };
        match char::from_u32(v) {
            Some(ch) => text.push(ch),
            None => {
                had_errors = true;
                text.push('\u{FFFD}');
            }
        }
    }
    if bytes.len() % 4 != 0 {
        text.push('\u{FFFD}');
    }
    (text, had_errors)
}

fn apply_line_endings(text: &str, mode: LineEndings) -> std::borrow::Cow<'_, str> {
    match mode {
        LineEndings::Keep => std::borrow::Cow::Borrowed(text),
        LineEndings::Lf | LineEndings::Crlf => {
            let mut out = String::with_capacity(text.len());
            let mut chars = text.chars().peekable();
            while let Some(c) = chars.next() {
                match c {
                    '\r' => {
                        if chars.peek() == Some(&'\n') {
                            chars.next();
                        }
                        out.push_str(if mode == LineEndings::Crlf {
                            "\r\n"
                        } else {
                            "\n"
                        });
                    }
                    '\n' => out.push_str(if mode == LineEndings::Crlf {
                        "\r\n"
                    } else {
                        "\n"
                    }),
                    _ => out.push(c),
                }
            }
            std::borrow::Cow::Owned(out)
        }
    }
}

/// Standard Arabic-script folding applied before encoding to the Arabic
/// codepages (see crate docs). Not counted as loss.
fn fold_char(c: char, target: &str) -> char {
    match (target, c) {
        ("windows-1256" | "iso-8859-6", '\u{06CC}') => '\u{064A}', // ی -> ي
        ("iso-8859-6", '\u{06A9}') => '\u{0643}',                  // ک -> ك
        _ => c,
    }
}

/// Encode `text` into `encoding`, applying BOM / line-ending options and
/// the unmappable-character policy, and reporting any loss.
pub fn encode(text: &str, encoding: &str, opts: &ConvertOptions) -> Result<Encoded, String> {
    let name = resolve(encoding).ok_or_else(|| format!("unknown encoding: {encoding}"))?;
    let text = apply_line_endings(text, opts.line_endings);
    let mut out: Vec<u8> = Vec::new();
    if opts.bom {
        out.extend_from_slice(bom_for(name));
    }
    let mut loss_count = 0usize;
    let mut loss_examples: Vec<char> = Vec::new();
    let note_loss = |c: char, loss_count: &mut usize, examples: &mut Vec<char>| {
        *loss_count += 1;
        if examples.len() < 32 && !examples.contains(&c) {
            examples.push(c);
        }
    };

    match name {
        "utf-8" => out.extend_from_slice(text.as_bytes()),
        "utf-16le" | "utf-16be" => {
            for u in text.encode_utf16() {
                out.extend_from_slice(&if name == "utf-16be" {
                    u.to_be_bytes()
                } else {
                    u.to_le_bytes()
                });
            }
        }
        "utf-32le" | "utf-32be" => {
            for c in text.chars() {
                out.extend_from_slice(&if name == "utf-32be" {
                    (c as u32).to_be_bytes()
                } else {
                    (c as u32).to_le_bytes()
                });
            }
        }
        "ascii" | "iso-8859-1" => {
            let limit: u32 = if name == "ascii" { 0x7F } else { 0xFF };
            for c in text.chars() {
                if (c as u32) <= limit {
                    out.push(c as u8);
                } else {
                    note_loss(c, &mut loss_count, &mut loss_examples);
                    push_unmappable(&mut out, c, opts.unmappable);
                }
            }
        }
        _ => {
            let enc = rs_encoding(name).expect("canonical legacy encoding");
            // encoding_rs replaces unmappable characters with HTML
            // entities; pre-scan so the caller's policy decides instead.
            // Mappability is probed per distinct character.
            let mut mappable: HashMap<char, bool> = HashMap::new();
            let mut transformed = String::with_capacity(text.len());
            for c in text.chars() {
                let c = fold_char(c, name);
                let ok = *mappable.entry(c).or_insert_with(|| {
                    if c.is_ascii() {
                        true
                    } else {
                        let s = c.to_string();
                        let (_, _, had_errors) = enc.encode(&s);
                        !had_errors
                    }
                });
                if ok {
                    transformed.push(c);
                } else {
                    note_loss(c, &mut loss_count, &mut loss_examples);
                    match opts.unmappable {
                        UnmappablePolicy::ReplaceQuestion => transformed.push('?'),
                        UnmappablePolicy::HtmlEntity => {
                            transformed.push_str(&format!("&#{};", c as u32))
                        }
                        UnmappablePolicy::Skip => {}
                    }
                }
            }
            let (cow, _, _) = enc.encode(&transformed);
            out.extend_from_slice(&cow);
        }
    }
    Ok(Encoded {
        bytes: out,
        loss_count,
        loss_examples,
    })
}

fn push_unmappable(out: &mut Vec<u8>, c: char, policy: UnmappablePolicy) {
    match policy {
        UnmappablePolicy::ReplaceQuestion => out.push(b'?'),
        UnmappablePolicy::HtmlEntity => {
            out.extend_from_slice(format!("&#{};", c as u32).as_bytes())
        }
        UnmappablePolicy::Skip => {}
    }
}

// ---------------------------------------------------------------------------
// Text plausibility scoring
// ---------------------------------------------------------------------------

/// Script bucket for mix penalties / reason strings. Han, Hiragana and
/// Katakana share a bucket because real Japanese mixes all three.
fn script_of(c: char) -> Option<&'static str> {
    Some(match c {
        '\u{00C0}'..='\u{024F}' | '\u{1E00}'..='\u{1EFF}' => "Latin",
        '\u{0370}'..='\u{03FF}' | '\u{1F00}'..='\u{1FFF}' => "Greek",
        '\u{0400}'..='\u{04FF}' | '\u{0500}'..='\u{052F}' => "Cyrillic",
        '\u{0530}'..='\u{058F}' => "Armenian",
        '\u{0590}'..='\u{05FF}' => "Hebrew",
        '\u{0600}'..='\u{06FF}' | '\u{0750}'..='\u{077F}' | '\u{08A0}'..='\u{08FF}' => {
            "Arabic/Persian"
        }
        '\u{0900}'..='\u{097F}' => "Devanagari",
        '\u{0E00}'..='\u{0E7F}' => "Thai",
        '\u{10A0}'..='\u{10FF}' => "Georgian",
        '\u{1100}'..='\u{11FF}' | '\u{3130}'..='\u{318F}' | '\u{AC00}'..='\u{D7A3}' => "Korean",
        '\u{3040}'..='\u{30FF}'
        | '\u{3400}'..='\u{4DBF}'
        | '\u{4E00}'..='\u{9FFF}'
        | '\u{F900}'..='\u{FAFF}' => "CJK",
        _ => return None,
    })
}

fn char_score(c: char) -> f64 {
    match c {
        '\t' | '\n' | '\r' => 0.3,
        ' ' => 0.8,
        'a'..='z' | 'A'..='Z' => 1.0,
        '0'..='9' => 0.6,
        '.' | ',' | ';' | ':' | '!' | '?' | '\'' | '"' | '(' | ')' | '-' => 0.5,
        '\u{20}'..='\u{7E}' => 0.0, // other ASCII punctuation
        '\u{FFFD}' => -8.0,
        '\u{200C}' => 3.2, // ZWNJ: strong Persian marker
        '\u{200D}' => 1.5, // ZWJ
        '\u{00A0}' => 0.6,
        // Controls (incl. C1: what undefined windows bytes and true
        // Latin-1 high bytes decode to), format chars, private use.
        '\u{00}'..='\u{1F}' | '\u{7F}'..='\u{9F}' => -6.0,
        '\u{200B}'
        | '\u{200E}'
        | '\u{200F}'
        | '\u{202A}'..='\u{202E}'
        | '\u{2060}'..='\u{2064}'
        | '\u{FEFF}' => -3.0,
        '\u{E000}'..='\u{F8FF}' => -5.0,
        // Latin-1 supplement.
        '\u{00D7}' | '\u{00F7}' => -0.3, // × ÷
        '\u{00C0}'..='\u{00FF}' => 2.3,
        '\u{00A1}' | '\u{00BF}' => 0.9, // ¡ ¿
        '\u{00AB}' | '\u{00BB}' => 1.0, // « »
        '\u{00A2}'..='\u{00A5}' => 1.0, // ¢ £ ¤ ¥
        '\u{00A9}' | '\u{00AE}' | '\u{00B0}' | '\u{00B1}' => 0.3,
        '\u{00A6}' | '\u{00A7}' | '\u{00A8}' | '\u{00AC}' | '\u{00AD}' | '\u{00AF}'
        | '\u{00B4}' | '\u{00B8}' => -0.8,
        '\u{00A0}'..='\u{00BF}' => 0.1,
        // Latin Extended.
        '\u{0100}'..='\u{017F}' => 2.1,
        '\u{0180}'..='\u{024F}' => 0.8,
        '\u{1E00}'..='\u{1EFF}' => 1.6,
        '\u{0250}'..='\u{02FF}' => -0.6, // IPA / spacing modifiers (ˆ ˜)
        '\u{0300}'..='\u{036F}' => 0.2,  // combining diacriticals
        // Greek.
        _ if ('\u{0370}'..='\u{03FF}').contains(&c) => {
            if "αειοντρσπυκμλΑΕΙΟΝΤΡΣΠΥΚΜΛ".contains(c) {
                3.1
            } else if "άέήίόύώΆΈΉΊΌΎΏϊϋΐΰ".contains(c) {
                2.7
            } else if c.is_alphabetic() {
                2.0
            } else {
                0.2
            }
        }
        '\u{1F00}'..='\u{1FFF}' => 1.2, // Greek extended (polytonic)
        // Cyrillic, weighted by Russian letter frequency. A wrong-codepage
        // decode keeps Cyrillic letters but scrambles the frequencies.
        _ if ('\u{0400}'..='\u{052F}').contains(&c) => {
            if "оеаинтсрвлОЕАИНТСРВЛ".contains(c) {
                3.15
            } else if "кмдпуяыьгзбчйКМДПУЯЫЬГЗБЧЙ".contains(c) {
                2.85
            } else if "хжшюцщэфъёХЖШЮЦЩЭФЪЁ".contains(c) {
                2.5
            } else if "іїєґІЇЄҐ".contains(c) {
                2.6 // Ukrainian
            } else if "ђѓѕјљњќћџЂЃЅЈЉЊЋЏ".contains(c) {
                1.6 // Serbian / Macedonian
            } else {
                0.4
            }
        }
        '\u{0530}'..='\u{058F}' => 1.8, // Armenian
        // Hebrew letters; points are rarer in subtitles.
        '\u{05D0}'..='\u{05EA}' => 2.7,
        '\u{0590}'..='\u{05FF}' => 0.8,
        // Arabic script. Persian-specific letters and ZWNJ (above) are
        // what separate windows-1256 from iso-8859-6: in iso-8859-6 those
        // bytes are C1 controls / undefined.
        _ if ('\u{0600}'..='\u{06FF}').contains(&c) => {
            if "گچپژک\u{06CC}".contains(c) {
                3.6 // Persian-specific: گ چ پ ژ ک ی
            } else if "المنهويربتعسدفقحخجشصضطظغزذثكةىؤئآأإء".contains(c)
            {
                3.1
            } else if "،؛؟".contains(c) {
                1.8
            } else if ('\u{0660}'..='\u{0669}').contains(&c)
                || ('\u{06F0}'..='\u{06F9}').contains(&c)
            {
                1.5
            } else if ('\u{064B}'..='\u{0652}').contains(&c) || c == '\u{0670}' {
                0.6 // vowel marks
            } else if c == '\u{0640}' {
                0.8 // tatweel
            } else if c.is_alphabetic() {
                2.4
            } else {
                0.2
            }
        }
        '\u{0750}'..='\u{077F}' | '\u{08A0}'..='\u{08FF}' => 1.2,
        '\u{FB50}'..='\u{FDFF}' | '\u{FE70}'..='\u{FEFF}' => -1.0, // presentation forms
        '\u{0900}'..='\u{097F}' => 2.2,                            // Devanagari
        // Thai: consonants/vowels high, combining marks lower but common.
        _ if ('\u{0E00}'..='\u{0E7F}').contains(&c) => {
            if c == '\u{0E31}'
                || ('\u{0E34}'..='\u{0E3A}').contains(&c)
                || ('\u{0E47}'..='\u{0E4E}').contains(&c)
            {
                2.0
            } else if ('\u{0E50}'..='\u{0E59}').contains(&c) {
                1.5
            } else {
                3.1
            }
        }
        '\u{10A0}'..='\u{10FF}' => 2.0, // Georgian
        '\u{AC00}'..='\u{D7A3}' => 3.0, // Hangul syllables
        '\u{1100}'..='\u{11FF}' | '\u{3130}'..='\u{318F}' => 1.5,
        '\u{3040}'..='\u{309F}' => 3.3, // Hiragana
        '\u{30A0}'..='\u{30FF}' => 3.1, // Katakana
        '\u{3400}'..='\u{4DBF}' | '\u{4E00}'..='\u{9FFF}' | '\u{F900}'..='\u{FAFF}' => {
            2.7 // Han
        }
        '\u{3000}'..='\u{303F}' => 1.6, // CJK punctuation
        '\u{FF01}'..='\u{FF60}' => 1.2, // fullwidth forms
        '\u{FF66}'..='\u{FF9D}' => 1.2, // halfwidth katakana
        // General punctuation: smart quotes / dashes are the signature
        // that separates windows-1252 from iso-8859-1/15.
        '\u{2018}' | '\u{2019}' | '\u{201C}' | '\u{201D}' | '\u{2013}' | '\u{2014}'
        | '\u{2026}' | '\u{2022}' => 1.6,
        '\u{201A}' | '\u{201E}' | '\u{2020}' | '\u{2021}' | '\u{2030}' | '\u{2039}'
        | '\u{203A}' => 0.9,
        '\u{2000}'..='\u{206F}' => 0.0,
        '\u{20A0}'..='\u{20BF}' => 1.4, // currency incl. €
        '\u{2122}' => 1.0,              // ™
        '\u{2100}'..='\u{214F}' => 0.0,
        '\u{2500}'..='\u{259F}' => -1.5, // box/block drawing (ibm866 artefacts)
        '\u{2190}'..='\u{2BFF}' => -0.8, // arrows / math / dingbats
        _ if (c as u32) >= 0x1F300 => 1.0, // emoji and pictographs
        _ if c.is_alphabetic() => 1.2,
        _ => -0.5,
    }
}

/// Average per-character plausibility of decoded text, plus its dominant
/// script. A minority-script share (e.g. Latin letters appearing inside
/// Arabic text under a wrong decode) is penalised.
fn score_text(text: &str) -> (f64, &'static str) {
    let mut total = 0.0f64;
    let mut n = 0usize;
    let mut script_counts: HashMap<&'static str, usize> = HashMap::new();
    let mut script_total = 0usize;
    // Vowel tracking for Cyrillic/Greek: scrambled decodes distort the
    // vowel ratio away from the natural ~0.4.
    let (mut cyr, mut cyr_vowels) = (0usize, 0usize);
    let (mut grk, mut grk_vowels) = (0usize, 0usize);
    // Non-ASCII case balance: real text is mostly lowercase, but several
    // wrong-codepage decodes (KOI8, ISO-8859-5, windows-1251 layouts)
    // turn lowercase bytes into uppercase letters.
    let (mut upper, mut lower) = (0usize, 0usize);
    let (mut ukr_specific, mut rus_specific) = (0usize, 0usize);
    for c in text.chars() {
        total += char_score(c);
        n += 1;
        if !c.is_ascii() {
            if c.is_uppercase() {
                upper += 1;
            } else if c.is_lowercase() {
                lower += 1;
            }
        }
        if "іїєґІЇЄҐ".contains(c) {
            ukr_specific += 1;
        }
        if "ыэъёЫЭЪЁ".contains(c) {
            rus_specific += 1;
        }
        if let Some(s) = script_of(c) {
            if c.is_alphabetic() {
                *script_counts.entry(s).or_insert(0) += 1;
                script_total += 1;
            }
        }
        if ('\u{0400}'..='\u{04FF}').contains(&c) && c.is_alphabetic() {
            cyr += 1;
            if "аеёиоуыэюяАЕЁИОУЫЭЮЯіїєІЇЄ".contains(c) {
                cyr_vowels += 1;
            }
        }
        if ('\u{0370}'..='\u{03FF}').contains(&c) && c.is_alphabetic() {
            grk += 1;
            if "αεηιουωάέήίόύώΑΕΗΙΟΥΩΆΈΉΊΌΎΏ".contains(c) {
                grk_vowels += 1;
            }
        }
    }
    if n == 0 {
        return (0.0, "empty");
    }
    let mut avg = total / n as f64;
    let (dominant, dom_count) = script_counts
        .iter()
        .max_by_key(|(_, &count)| count)
        .map(|(s, &count)| (*s, count))
        .unwrap_or(("Latin", 0));
    if script_total >= 8 {
        let minority_ratio = 1.0 - dom_count as f64 / script_total as f64;
        avg -= minority_ratio * 1.2;
    }
    for (letters, vowels) in [(cyr, cyr_vowels), (grk, grk_vowels)] {
        if letters >= 20 {
            let ratio = vowels as f64 / letters as f64;
            if !(0.28..=0.55).contains(&ratio) {
                avg -= 0.35;
            }
        }
    }
    if upper + lower >= 10 {
        let ratio = upper as f64 / (upper + lower) as f64;
        if ratio > 0.35 {
            avg -= (ratio - 0.35) * 2.0;
        }
    }
    // Ukrainian-specific and Russian-specific letters do not co-occur in
    // real text; together they mean a koi8-r/koi8-u mix-up.
    if ukr_specific > 0 && rus_specific > 0 {
        avg -= 0.25;
    }
    (avg, dominant)
}

// ---------------------------------------------------------------------------
// Mojibake (double-encoded UTF-8)
// ---------------------------------------------------------------------------

/// Characters that appear when UTF-8 lead bytes are read as windows-1252
/// (Ã Â Ø Ù Ð Ñ â ...) followed by a continuation-byte character.
fn mojibake_markers(text: &str) -> usize {
    let chars: Vec<char> = text.chars().collect();
    let mut count = 0;
    for w in chars.windows(2) {
        let lead = matches!(w[0], 'Ã' | 'Â' | 'Ø' | 'Ù' | 'Ð' | 'Ñ' | 'â' | 'ð' | 'þ');
        let cont = ('\u{0080}'..='\u{00BF}').contains(&w[1])
            || matches!(
                w[1],
                '€' | '‚'
                    | 'ƒ'
                    | '„'
                    | '…'
                    | '†'
                    | '‡'
                    | 'ˆ'
                    | '‰'
                    | 'Š'
                    | '‹'
                    | 'Œ'
                    | 'Ž'
                    | '‘'
                    | '’'
                    | '“'
                    | '”'
                    | '•'
                    | '–'
                    | '—'
                    | '˜'
                    | '™'
                    | 'š'
                    | '›'
                    | 'œ'
                    | 'ž'
                    | 'Ÿ'
            );
        if lead && cont {
            count += 1;
        }
    }
    count
}

/// Strictly re-encode `text` into a legacy encoding; None if any character
/// is unmappable there.
fn try_reencode(text: &str, name: &str) -> Option<Vec<u8>> {
    match name {
        "iso-8859-1" => {
            if text.chars().all(|c| (c as u32) <= 0xFF) {
                Some(text.chars().map(|c| c as u8).collect())
            } else {
                None
            }
        }
        _ => {
            let enc = rs_encoding(name)?;
            let (cow, _, had_errors) = enc.encode(text);
            if had_errors {
                None
            } else {
                Some(cow.into_owned())
            }
        }
    }
}

/// One mojibake-repair pass; returns (repaired text, route taken).
fn fix_mojibake_once(text: &str) -> Option<(String, &'static str)> {
    let non_ascii = text.chars().filter(|c| !c.is_ascii()).count();
    if non_ascii < 2 {
        return None;
    }
    let markers = mojibake_markers(text);
    let (orig_score, _) = score_text(text);
    let mut best: Option<(String, &'static str, f64)> = None;
    for route in ["windows-1252", "windows-1256", "iso-8859-1"] {
        // The 1252/8859-1 routes need visible mojibake markers; the 1256
        // route produces Arabic-looking gibberish without them, so it is
        // gated on strict UTF-8 validity + score improvement instead.
        if route != "windows-1256" && markers == 0 {
            continue;
        }
        let Some(bytes) = try_reencode(text, route) else {
            continue;
        };
        let Ok(candidate) = std::str::from_utf8(&bytes) else {
            continue;
        };
        if candidate == text || candidate.chars().all(|c| c.is_ascii()) {
            continue;
        }
        if mojibake_markers(candidate) >= markers && route != "windows-1256" {
            continue;
        }
        let (cand_score, _) = score_text(candidate);
        if cand_score <= orig_score + 0.05 {
            continue;
        }
        if best.as_ref().map_or(true, |(_, _, s)| cand_score > *s) {
            best = Some((candidate.to_string(), route, cand_score));
        }
    }
    best.map(|(t, route, _)| (t, route))
}

/// Repair double-encoded UTF-8 text (e.g. `Ø³Ù„Ø§Ù…` for سلام, `cafÃ©`
/// for café), whether the UTF-8 bytes were misread as windows-1252,
/// windows-1256 or iso-8859-1. Returns None when the text does not look
/// double-encoded. Applied repeatedly for multiply-encoded text.
pub fn fix_mojibake(text: &str) -> Option<String> {
    let mut current = text.to_string();
    let mut fixed_any = false;
    for _ in 0..3 {
        match fix_mojibake_once(&current) {
            Some((next, _)) => {
                current = next;
                fixed_any = true;
            }
            None => break,
        }
    }
    fixed_any.then_some(current)
}

// ---------------------------------------------------------------------------
// Detection
// ---------------------------------------------------------------------------

fn detection(
    encoding: &str,
    confidence: u8,
    alternatives: Vec<(String, u8)>,
    reason: String,
    mojibake: bool,
) -> Detection {
    Detection {
        encoding: encoding.to_string(),
        confidence,
        alternatives,
        reason,
        mojibake,
    }
}

/// Fraction of fixed-size groups whose bytes match a UTF-16/32 NUL pattern
/// for mostly-ASCII text. `positions` = (index of the ASCII byte, group
/// size); all other bytes in the group must be zero.
fn nul_pattern_ratio(bytes: &[u8], ascii_pos: usize, group: usize) -> f64 {
    let groups = bytes.len() / group;
    if groups < 4 {
        return 0.0;
    }
    let mut good = 0usize;
    for g in 0..groups {
        let chunk = &bytes[g * group..(g + 1) * group];
        let a = chunk[ascii_pos];
        if (a == b'\t' || a == b'\n' || a == b'\r' || (0x20..=0x7E).contains(&a))
            && chunk
                .iter()
                .enumerate()
                .all(|(i, &b)| i == ascii_pos || b == 0)
        {
            good += 1;
        }
    }
    good as f64 / groups as f64
}

const CANDIDATES: &[&str] = &[
    "windows-1256",
    "iso-8859-6",
    "windows-1252",
    "iso-8859-1",
    "iso-8859-15",
    "windows-1251",
    "koi8-r",
    "koi8-u",
    "iso-8859-5",
    "windows-1253",
    "windows-1254",
    "windows-1255",
    "windows-1250",
    "iso-8859-2",
    "shift_jis",
    "euc-jp",
    "euc-kr",
    "gbk",
    "big5",
    "windows-874",
];

/// Small prior adjustments reflecting how common each encoding is in
/// subtitle files; only ever breaks near-ties.
fn prior(name: &str) -> f64 {
    match name {
        "windows-1252" | "windows-1256" => 0.04,
        "windows-1251" => 0.03,
        // koi8-r/u decode most Russian text identically; prefer koi8-r
        // unless Ukrainian-specific letters actually appear.
        "koi8-r" => 0.10,
        "koi8-u" => -0.06,
        "shift_jis" | "gbk" | "euc-kr" => 0.02,
        "iso-8859-1" => -0.02,
        _ => 0.0,
    }
}

/// Detect the encoding of `bytes`.
pub fn detect(bytes: &[u8]) -> Detection {
    // 1. Byte-order marks (UTF-32 before UTF-16: FF FE 00 00 shares the
    //    UTF-16LE prefix).
    for (bom, name) in [
        (&[0xFF, 0xFE, 0x00, 0x00][..], "utf-32le"),
        (&[0x00, 0x00, 0xFE, 0xFF][..], "utf-32be"),
        (&[0xEF, 0xBB, 0xBF][..], "utf-8"),
        (&[0xFF, 0xFE][..], "utf-16le"),
        (&[0xFE, 0xFF][..], "utf-16be"),
    ] {
        if bytes.starts_with(bom) {
            let mut mojibake = false;
            let mut reason = format!("{name} byte order mark");
            if name == "utf-8" {
                if let Ok(text) = std::str::from_utf8(&bytes[bom.len()..]) {
                    if let Some((_, route)) = fix_mojibake_once(text) {
                        mojibake = true;
                        reason = format!(
                            "utf-8 byte order mark, but text is double-encoded \
                             (mojibake via {route})"
                        );
                    }
                }
            }
            return detection(name, 100, Vec::new(), reason, mojibake);
        }
    }

    if bytes.is_empty() {
        return detection(
            "ascii",
            50,
            Vec::new(),
            "empty input; ASCII/UTF-8 compatible".to_string(),
            false,
        );
    }

    // 2. UTF-32 / UTF-16 without BOM, via NUL pattern.
    for (ascii_pos, group, name) in [
        (0usize, 4usize, "utf-32le"),
        (3, 4, "utf-32be"),
        (0, 2, "utf-16le"),
        (1, 2, "utf-16be"),
    ] {
        let ratio = nul_pattern_ratio(bytes, ascii_pos, group);
        let opposite = nul_pattern_ratio(bytes, group - 1 - ascii_pos, group);
        if ratio > 0.20 && opposite < 0.02 {
            let conf = (72.0 + ratio * 25.0).min(92.0) as u8;
            return detection(
                name,
                conf,
                Vec::new(),
                format!("{name} without BOM: NUL byte pattern"),
                false,
            );
        }
    }

    // 3. Pure ASCII.
    if bytes.iter().all(|&b| b < 0x80) {
        return detection(
            "ascii",
            99,
            vec![("utf-8".to_string(), 99)],
            "pure ASCII (ASCII/UTF-8 compatible)".to_string(),
            false,
        );
    }

    // 4. Strictly valid UTF-8 with non-ASCII content.
    if let Ok(text) = std::str::from_utf8(bytes) {
        if let Some((_, route)) = fix_mojibake_once(text) {
            return detection(
                "utf-8",
                92,
                Vec::new(),
                format!(
                    "valid UTF-8 but double-encoded (mojibake): re-encoding \
                     as {route} yields valid UTF-8"
                ),
                true,
            );
        }
        return detection(
            "utf-8",
            98,
            Vec::new(),
            "strictly valid UTF-8 with non-ASCII characters".to_string(),
            false,
        );
    }

    // 5. Legacy candidates: decode + script scoring, chardetng bonus.
    let sample = &bytes[..bytes.len().min(64 * 1024)];
    let mut detector = chardetng::EncodingDetector::new();
    detector.feed(sample, true);
    let guess = detector.guess(None, false);
    let guess_name = resolve(guess.name());

    let mut candidates: Vec<&'static str> = CANDIDATES.to_vec();
    if let Some(g) = guess_name {
        if !candidates.contains(&g) && !g.starts_with("utf-") && g != "ascii" {
            candidates.push(g);
        }
    }

    let mut scored: Vec<(&'static str, f64, &'static str)> = candidates
        .iter()
        .map(|&name| {
            let (text, _) = decode_canonical(sample, name);
            let (mut score, script) = score_text(&text);
            score += prior(name);
            if name == "windows-1256" {
                // Persian-specific letters / ZWNJ strongly favour 1256
                // over iso-8859-6 (where those bytes are controls).
                let persian = text
                    .chars()
                    .filter(|c| "گچپژک\u{06CC}\u{200C}".contains(*c))
                    .count();
                score += (persian.min(10) as f64) * 0.02;
            }
            if Some(name) == guess_name {
                score += 0.15;
            }
            (name, score, script)
        })
        .collect();
    scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));

    let (best, best_score, script) = scored[0];
    let margin = best_score - scored.get(1).map_or(best_score - 1.0, |s| s.1);
    let size_factor = (bytes.len().min(1500) as f64 / 1500.0) * 12.0;
    let mut conf = 58.0 + margin * 28.0 + size_factor;
    if bytes.len() < 60 {
        conf = conf.min(78.0);
    }
    if bytes.len() < 24 {
        conf = conf.min(62.0);
    }
    let conf = conf.clamp(40.0, 97.0) as u8;

    let mut alternatives: Vec<(String, u8)> = Vec::new();
    for (i, (name, score, _)) in scored.iter().skip(1).take(4).enumerate() {
        let c = (conf as f64 - 8.0 - (best_score - score) * 25.0 - i as f64 * 4.0)
            .clamp(5.0, (conf.saturating_sub(3)).max(5) as f64) as u8;
        alternatives.push((name.to_string(), c));
    }

    let reason = if Some(best) == guess_name {
        format!("{script} script letter scoring; chardetng agrees")
    } else if let Some(g) = guess_name {
        format!("{script} script letter scoring; chardetng suggested {g}")
    } else {
        format!("{script} script letter scoring")
    };
    detection(best, conf, alternatives, reason, false)
}

// ---------------------------------------------------------------------------
// Conversion, HTML/XML charset rewriting, preview
// ---------------------------------------------------------------------------

fn target_label(target: &str) -> String {
    resolve(target)
        .map(|c| c.to_string())
        .unwrap_or_else(|| target.to_string())
}

/// Rewrite the charset declaration of an HTML document to `target`:
/// `<meta charset="...">` and `<meta http-equiv="Content-Type"
/// content="...; charset=...">` are updated in place; if neither exists
/// but a `<head>`/`<html>` tag does, a meta tag is inserted after it.
/// Non-HTML text is returned unchanged.
pub fn rewrite_html_charset(text: &str, target: &str) -> String {
    let label = target_label(target);
    let lower = text.to_ascii_lowercase();
    let mut search_from = 0;
    while let Some(rel) = lower[search_from..].find("<meta") {
        let tag_start = search_from + rel;
        let Some(rel_end) = lower[tag_start..].find('>') else {
            break;
        };
        let tag_end = tag_start + rel_end;
        if let Some(rel_cs) = lower[tag_start..tag_end].find("charset") {
            let after = tag_start + rel_cs + "charset".len();
            if let Some((val_start, val_end)) = attr_value_span(text, after, tag_end) {
                let mut out = String::with_capacity(text.len() + label.len());
                out.push_str(&text[..val_start]);
                out.push_str(&label);
                out.push_str(&text[val_end..]);
                return out;
            }
        }
        search_from = tag_end + 1;
    }
    // No charset declaration: insert one after <head...> or <html...>.
    for tag in ["<head", "<html"] {
        if let Some(start) = lower.find(tag) {
            if let Some(rel_end) = lower[start..].find('>') {
                let insert_at = start + rel_end + 1;
                let mut out = String::with_capacity(text.len() + 32);
                out.push_str(&text[..insert_at]);
                out.push_str(&format!("<meta charset=\"{label}\">"));
                out.push_str(&text[insert_at..]);
                return out;
            }
        }
    }
    text.to_string()
}

/// Given the offset just after an attribute name, find the span of its
/// value (`= "value"`, `='value'`, `=value`, also `charset=value` inside a
/// `content` attribute where the value ends at `;`, quote or space).
fn attr_value_span(text: &str, mut i: usize, limit: usize) -> Option<(usize, usize)> {
    let bytes = text.as_bytes();
    while i < limit && (bytes[i] as char).is_whitespace() {
        i += 1;
    }
    if i >= limit || bytes[i] != b'=' {
        return None;
    }
    i += 1;
    while i < limit && (bytes[i] as char).is_whitespace() {
        i += 1;
    }
    if i >= limit {
        return None;
    }
    if bytes[i] == b'"' || bytes[i] == b'\'' {
        let quote = bytes[i];
        let start = i + 1;
        let mut end = start;
        while end < limit && bytes[end] != quote {
            end += 1;
        }
        Some((start, end))
    } else {
        let start = i;
        let mut end = start;
        while end < limit
            && !(bytes[end] as char).is_whitespace()
            && !matches!(bytes[end], b'>' | b';' | b'"' | b'\'' | b'/')
        {
            end += 1;
        }
        (end > start).then_some((start, end))
    }
}

/// Rewrite the `encoding="..."` of an XML declaration to `target`
/// (inserting it if the declaration has none). Text without an XML
/// declaration is returned unchanged.
pub fn rewrite_xml_encoding(text: &str, target: &str) -> String {
    let label = target_label(target);
    let trimmed = text.trim_start_matches('\u{FEFF}');
    let offset = text.len() - trimmed.len();
    if !trimmed.starts_with("<?xml") {
        return text.to_string();
    }
    let Some(rel_end) = trimmed.find("?>") else {
        return text.to_string();
    };
    let decl_end = offset + rel_end;
    let lower = text.to_ascii_lowercase();
    if let Some(rel) = lower[offset..decl_end].find("encoding") {
        let after = offset + rel + "encoding".len();
        if let Some((val_start, val_end)) = attr_value_span(text, after, decl_end) {
            let mut out = String::with_capacity(text.len() + label.len());
            out.push_str(&text[..val_start]);
            out.push_str(&label);
            out.push_str(&text[val_end..]);
            return out;
        }
    }
    let mut out = String::with_capacity(text.len() + 24);
    out.push_str(&text[..decl_end]);
    out.push_str(&format!(" encoding=\"{label}\""));
    out.push_str(&text[decl_end..]);
    out
}

fn looks_like_html(text: &str) -> bool {
    let head: String = text
        .chars()
        .take(4096)
        .collect::<String>()
        .to_ascii_lowercase();
    head.contains("<html")
        || head.contains("<!doctype html")
        || head.contains("<head")
        || (head.contains("<meta") && head.contains("charset"))
}

fn looks_like_xml(text: &str) -> bool {
    text.trim_start_matches('\u{FEFF}').starts_with("<?xml")
}

/// Convert `bytes` from `from` (None or `"auto"` = detect; mojibake is
/// repaired when detection is automatic) to encoding `to`. HTML meta
/// charset and XML declaration encoding are rewritten to the target when
/// the text looks like HTML/XML.
pub fn convert_bytes(
    bytes: &[u8],
    from: Option<&str>,
    to: &str,
    opts: &ConvertOptions,
) -> Result<Conversion, String> {
    let detection = detect(bytes);
    let auto = match from {
        None => true,
        Some(f) => f.trim().is_empty() || f.trim().eq_ignore_ascii_case("auto"),
    };
    let source = if auto {
        detection.encoding.clone()
    } else {
        resolve(from.unwrap())
            .ok_or_else(|| format!("unknown encoding: {}", from.unwrap()))?
            .to_string()
    };
    let (mut text, _) = decode(bytes, &source)?;
    if auto && detection.mojibake {
        if let Some(fixed) = fix_mojibake(&text) {
            text = fixed;
        }
    }
    if looks_like_xml(&text) {
        text = rewrite_xml_encoding(&text, to);
    }
    if looks_like_html(&text) {
        text = rewrite_html_charset(&text, to);
    }
    let encoded = encode(&text, to, opts)?;
    Ok(Conversion {
        bytes: encoded.bytes,
        detection,
        source_encoding: source,
        loss_count: encoded.loss_count,
        loss_examples: encoded.loss_examples,
    })
}

/// Decode (with `encoding`, or `"auto"` to detect) and return at most
/// `max_chars` characters. Unknown encodings yield an empty string.
pub fn preview(bytes: &[u8], encoding: &str, max_chars: usize) -> String {
    let name = if encoding.trim().eq_ignore_ascii_case("auto") {
        detect(bytes).encoding
    } else {
        encoding.to_string()
    };
    match decode(bytes, &name) {
        Ok((text, _)) => text.chars().take(max_chars).collect(),
        Err(_) => String::new(),
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn enc(text: &str, encoding: &str) -> Vec<u8> {
        let out = encode(text, encoding, &ConvertOptions::default()).unwrap();
        assert_eq!(
            out.loss_count, 0,
            "fixture text not encodable as {encoding}: {:?}",
            out.loss_examples
        );
        out.bytes
    }

    fn assert_detect(bytes: &[u8], expected: &str) -> Detection {
        let d = detect(bytes);
        assert_eq!(d.encoding, expected, "expected {expected}, got {d:?}");
        d
    }

    /// Persian sentence with گ چ پ ژ, ک (U+06A9) and ZWNJ; ی is written
    /// with U+064A because windows-1256 has no U+06CC.
    fn persian() -> String {
        let s = "این یک متن فارسی است که برای آزمایش تشخیص رمزگذاری نوشته شده است \
                 و حروف گ چ پ ژ و کتاب و گل و پنجره و چراغ و ژاله دارد و \
                 می\u{200C}شود و نمی\u{200C}دانم و کتاب\u{200C}ها را هم شامل می\u{200C}شود \
                 و درباره زندگی روزانه و فرهنگ و تاریخ مردم این سرزمین سخن می\u{200C}گوید.";
        s.replace('\u{06CC}', "\u{064A}")
            .replace('\u{0643}', "\u{06A9}")
    }

    fn arabic() -> &'static str {
        "هذا نص عربي طويل يستخدم لاختبار اكتشاف الترميز ويحتوي على كلمات كثيرة \
         ومتنوعة في الجمل المختلفة والفقرات المتعددة التي تتحدث عن الحياة اليومية \
         والثقافة والتاريخ في المدينة الكبيرة."
    }

    fn western() -> &'static str {
        "Le café français coûte 5 € — « très bon », dit-elle; naïve façade, \
         hôtel, Noël, être ou ne pas être. Deutsche Grüße: Größe, Mädchen, \
         Straße, Übung, Öl, Äpfel, \u{201C}Anführungszeichen\u{201D} und …"
    }

    fn russian() -> &'static str {
        "Это длинный русский текст для проверки определения кодировки, который \
         содержит много разных слов и предложений о повседневной жизни, культуре \
         и истории страны, а также о людях, которые живут в большом городе."
    }

    #[test]
    fn all_encodings_sorted_by_codepage() {
        let all = all_encodings();
        let pages: Vec<Option<u32>> = all.iter().map(|e| e.codepage).collect();
        let mut sorted = pages.clone();
        sorted.sort_by(|a, b| match (a, b) {
            (Some(x), Some(y)) => x.cmp(y),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => std::cmp::Ordering::Equal,
        });
        assert_eq!(pages, sorted);
        assert_eq!(all.last().unwrap().codepage, None);
        for (name, page) in [
            ("windows-1256", 1256),
            ("windows-1252", 1252),
            ("windows-1251", 1251),
            ("windows-874", 874),
            ("shift_jis", 932),
            ("gbk", 936),
            ("euc-kr", 949),
            ("big5", 950),
            ("iso-8859-1", 28591),
            ("utf-8", 65001),
            ("utf-16le", 1200),
            ("utf-16be", 1201),
            ("utf-32le", 12000),
            ("utf-32be", 12001),
            ("ascii", 20127),
        ] {
            let info = all.iter().find(|e| e.name == name).unwrap();
            assert_eq!(info.codepage, Some(page), "{name}");
            assert!(info.can_encode, "{name}");
        }
    }

    #[test]
    fn aliases_resolve() {
        for (alias, canonical) in [
            ("cp1256", "windows-1256"),
            ("windows1256", "windows-1256"),
            ("WINDOWS_1256", "windows-1256"),
            ("cp-1251", "windows-1251"),
            ("utf8", "utf-8"),
            ("UTF-8", "utf-8"),
            ("unicode", "utf-16le"),
            ("utf16", "utf-16le"),
            ("ansi", "windows-1252"),
            ("latin1", "iso-8859-1"),
            ("sjis", "shift_jis"),
            ("Shift-JIS", "shift_jis"),
            ("cp932", "shift_jis"),
            ("cp936", "gbk"),
            ("cp949", "euc-kr"),
            ("us-ascii", "ascii"),
            ("iso8859-6", "iso-8859-6"),
            ("koi8_r", "koi8-r"),
        ] {
            assert_eq!(
                encoding_by_name(alias).map(|e| e.name),
                Some(canonical.to_string()),
                "{alias}"
            );
        }
        assert!(encoding_by_name("not-an-encoding").is_none());
        assert!(decode(b"x", "not-an-encoding").is_err());
        assert!(encode("x", "not-an-encoding", &ConvertOptions::default()).is_err());
    }

    #[test]
    fn detect_persian_windows_1256() {
        let bytes = enc(&persian(), "windows-1256");
        let d = assert_detect(&bytes, "windows-1256");
        assert!(d.confidence >= 80, "{d:?}");
        assert!(!d.alternatives.is_empty() && d.alternatives.len() <= 4);
    }

    #[test]
    fn detect_arabic_iso_8859_6() {
        let bytes = enc(arabic(), "iso-8859-6");
        assert_detect(&bytes, "iso-8859-6");
    }

    #[test]
    fn detect_western_windows_1252() {
        // € and smart quotes exist only in windows-1252, not iso-8859-1/15.
        let bytes = enc(western(), "windows-1252");
        assert_detect(&bytes, "windows-1252");
    }

    #[test]
    fn detect_russian_windows_1251() {
        assert_detect(&enc(russian(), "windows-1251"), "windows-1251");
    }

    #[test]
    fn detect_russian_koi8_r() {
        assert_detect(&enc(russian(), "koi8-r"), "koi8-r");
    }

    #[test]
    fn detect_japanese_shift_jis() {
        let ja = "これはエンコーディング検出をテストするための長い日本語のテキストです。\
                  日常生活や文化、歴史についてのさまざまな文章が含まれています。\
                  東京は日本の首都であり、多くの人々が住んでいます。";
        assert_detect(&enc(ja, "shift_jis"), "shift_jis");
    }

    #[test]
    fn detect_chinese_gbk() {
        let zh = "这是一段用于测试编码检测的中文文本，包含许多关于日常生活、文化和历史的\
                  不同句子。北京是中国的首都，有很多人住在那里学习和工作。";
        assert_detect(&enc(zh, "gbk"), "gbk");
    }

    #[test]
    fn detect_korean_euc_kr() {
        let ko = "이것은 인코딩 감지를 테스트하기 위한 긴 한국어 텍스트입니다. \
                  일상 생활과 문화, 역사에 대한 다양한 문장이 포함되어 있습니다. \
                  서울은 대한민국의 수도입니다.";
        assert_detect(&enc(ko, "euc-kr"), "euc-kr");
    }

    #[test]
    fn detect_greek_windows_1253() {
        let el = "Αυτό είναι ένα μεγάλο ελληνικό κείμενο για τη δοκιμή ανίχνευσης \
                  κωδικοποίησης, με πολλές λέξεις και προτάσεις για την καθημερινή \
                  ζωή, τον πολιτισμό και την ιστορία της χώρας.";
        assert_detect(&enc(el, "windows-1253"), "windows-1253");
    }

    #[test]
    fn detect_thai_windows_874() {
        let th = "นี่คือข้อความภาษาไทยที่ยาวสำหรับการทดสอบการตรวจจับการเข้ารหัส \
                  ซึ่งมีประโยคต่างๆ มากมายเกี่ยวกับชีวิตประจำวัน วัฒนธรรม \
                  และประวัติศาสตร์ของประเทศ";
        assert_detect(&enc(th, "windows-874"), "windows-874");
    }

    #[test]
    fn detect_boms() {
        let text = "Hello, سلام, café";
        for (name, bom) in [
            ("utf-8", &[0xEF, 0xBB, 0xBF][..]),
            ("utf-16le", &[0xFF, 0xFE][..]),
            ("utf-16be", &[0xFE, 0xFF][..]),
            ("utf-32le", &[0xFF, 0xFE, 0x00, 0x00][..]),
            ("utf-32be", &[0x00, 0x00, 0xFE, 0xFF][..]),
        ] {
            let opts = ConvertOptions {
                bom: true,
                ..Default::default()
            };
            let bytes = encode(text, name, &opts).unwrap().bytes;
            assert!(bytes.starts_with(bom), "{name}");
            let d = assert_detect(&bytes, name);
            assert_eq!(d.confidence, 100);
            assert_eq!(decode(&bytes, name).unwrap().0, text);
        }
    }

    #[test]
    fn detect_ascii_and_utf8() {
        let d = assert_detect(b"Just plain ASCII subtitle text.\n", "ascii");
        assert_eq!(d.confidence, 99);
        let d = assert_detect("سلام دنیا، این یک متن است".as_bytes(), "utf-8");
        assert_eq!(d.confidence, 98);
        assert!(!d.mojibake);
    }

    #[test]
    fn detect_utf16_without_bom() {
        let text = "This is a longer English subtitle line without any BOM at all.";
        for name in ["utf-16le", "utf-16be"] {
            let bytes = enc(text, name);
            let d = assert_detect(&bytes, name);
            assert!(d.confidence >= 80, "{d:?}");
        }
    }

    #[test]
    fn mojibake_persian_and_western() {
        // UTF-8 bytes misread as windows-1252, then stored as UTF-8.
        let fa = "سلام دنیا، این یک متن فارسی است که خراب شده است";
        let mangled = decode(fa.as_bytes(), "windows-1252").unwrap().0;
        assert_eq!(fix_mojibake(&mangled).as_deref(), Some(fa));
        let d = detect(mangled.as_bytes());
        assert_eq!(d.encoding, "utf-8");
        assert!(d.mojibake, "{d:?}");
        assert!(d.reason.contains("double-encoded"), "{d:?}");

        let fr = "Café — naïve façade, hôtel, Noël, Größe, très bon";
        let mangled = decode(fr.as_bytes(), "windows-1252").unwrap().0;
        assert_eq!(fix_mojibake(&mangled).as_deref(), Some(fr));

        // UTF-8 bytes misread as windows-1256.
        let mangled = decode(fa.as_bytes(), "windows-1256").unwrap().0;
        assert_eq!(fix_mojibake(&mangled).as_deref(), Some(fa));

        // Clean text is not "repaired".
        assert_eq!(fix_mojibake(fa), None);
        assert_eq!(fix_mojibake(fr), None);
        assert_eq!(fix_mojibake("plain ascii"), None);
    }

    #[test]
    fn round_trips_through_utf8() {
        for (text, name) in [
            (persian(), "windows-1256"),
            (arabic().to_string(), "iso-8859-6"),
            (western().to_string(), "windows-1252"),
            (russian().to_string(), "windows-1251"),
            (russian().to_string(), "koi8-r"),
        ] {
            let original = enc(&text, name);
            let to_utf8 =
                convert_bytes(&original, Some(name), "utf-8", &ConvertOptions::default()).unwrap();
            assert_eq!(to_utf8.source_encoding, name);
            assert_eq!(to_utf8.loss_count, 0);
            let back = convert_bytes(
                &to_utf8.bytes,
                Some("utf-8"),
                name,
                &ConvertOptions::default(),
            )
            .unwrap();
            assert_eq!(back.bytes, original, "{name} round trip");
            assert_eq!(back.loss_count, 0);
        }
    }

    #[test]
    fn auto_convert_detects_source() {
        let original = enc(&persian(), "windows-1256");
        let conv = convert_bytes(&original, None, "utf-8", &ConvertOptions::default()).unwrap();
        assert_eq!(conv.source_encoding, "windows-1256");
        assert_eq!(String::from_utf8(conv.bytes).unwrap(), persian());
        let conv =
            convert_bytes(&original, Some("auto"), "utf-8", &ConvertOptions::default()).unwrap();
        assert_eq!(conv.source_encoding, "windows-1256");
    }

    #[test]
    fn encode_utf16_utf32_and_bom_toggle() {
        let text = "Aé سلام \u{1F600}";
        for name in ["utf-16le", "utf-16be", "utf-32le", "utf-32be", "utf-8"] {
            let no_bom = encode(text, name, &ConvertOptions::default()).unwrap();
            assert_eq!(no_bom.loss_count, 0);
            assert_eq!(
                decode(&no_bom.bytes, name).unwrap(),
                (text.to_string(), false)
            );
            let with_bom = encode(
                text,
                name,
                &ConvertOptions {
                    bom: true,
                    ..Default::default()
                },
            )
            .unwrap();
            assert!(with_bom.bytes.len() > no_bom.bytes.len(), "{name}");
            assert_eq!(decode(&with_bom.bytes, name).unwrap().0, text);
        }
        // Legacy targets ignore the BOM option.
        let legacy = encode(
            "café",
            "windows-1252",
            &ConvertOptions {
                bom: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(legacy.bytes, vec![b'c', b'a', b'f', 0xE9]);
    }

    #[test]
    fn line_endings_options() {
        let text = "one\ntwo\r\nthree\rfour";
        let lf = encode(
            text,
            "utf-8",
            &ConvertOptions {
                line_endings: LineEndings::Lf,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            String::from_utf8(lf.bytes).unwrap(),
            "one\ntwo\nthree\nfour"
        );
        let crlf = encode(
            text,
            "utf-8",
            &ConvertOptions {
                line_endings: LineEndings::Crlf,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            String::from_utf8(crlf.bytes).unwrap(),
            "one\r\ntwo\r\nthree\r\nfour"
        );
        let keep = encode(text, "utf-8", &ConvertOptions::default()).unwrap();
        assert_eq!(String::from_utf8(keep.bytes).unwrap(), text);
    }

    #[test]
    fn unmappable_policies_and_loss_report() {
        let text = "سلام"; // 4 Arabic letters, none in windows-1252
        let q = encode(text, "windows-1252", &ConvertOptions::default()).unwrap();
        assert_eq!(q.bytes, b"????");
        assert_eq!(q.loss_count, 4);
        assert_eq!(q.loss_examples.len(), 4);

        let ent = encode(
            text,
            "windows-1252",
            &ConvertOptions {
                unmappable: UnmappablePolicy::HtmlEntity,
                ..Default::default()
            },
        )
        .unwrap();
        let ent_text = String::from_utf8(ent.bytes).unwrap();
        assert!(ent_text.starts_with("&#"), "{ent_text}");
        assert_eq!(ent.loss_count, 4);

        let skip = encode(
            "aسلامb",
            "windows-1252",
            &ConvertOptions {
                unmappable: UnmappablePolicy::Skip,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(skip.bytes, b"ab");
        assert_eq!(skip.loss_count, 4);
    }

    #[test]
    fn persian_yeh_folds_into_windows_1256() {
        // U+06CC has no windows-1256 codepoint; it folds to U+064A.
        let out = encode("ی", "windows-1256", &ConvertOptions::default()).unwrap();
        assert_eq!(out.loss_count, 0);
        assert_eq!(decode(&out.bytes, "windows-1256").unwrap().0, "\u{064A}");
    }

    #[test]
    fn html_charset_rewrite() {
        let html = "<html><head><meta charset=\"windows-1256\"><title>x</title></head></html>";
        assert_eq!(
            rewrite_html_charset(html, "utf-8"),
            "<html><head><meta charset=\"utf-8\"><title>x</title></head></html>"
        );
        let html = "<META HTTP-EQUIV=\"Content-Type\" CONTENT=\"text/html; charset=iso-8859-1\">";
        assert_eq!(
            rewrite_html_charset(html, "utf-8"),
            "<META HTTP-EQUIV=\"Content-Type\" CONTENT=\"text/html; charset=utf-8\">"
        );
        let html = "<html><head><title>x</title></head><body>hi</body></html>";
        assert!(rewrite_html_charset(html, "utf-8").contains("<head><meta charset=\"utf-8\">"));
        assert_eq!(rewrite_html_charset("plain text", "utf-8"), "plain text");
    }

    #[test]
    fn xml_encoding_rewrite() {
        let xml = "<?xml version=\"1.0\" encoding=\"windows-1256\"?><root/>";
        assert_eq!(
            rewrite_xml_encoding(xml, "utf-8"),
            "<?xml version=\"1.0\" encoding=\"utf-8\"?><root/>"
        );
        let xml = "<?xml version=\"1.0\"?><root/>";
        assert_eq!(
            rewrite_xml_encoding(xml, "utf-8"),
            "<?xml version=\"1.0\" encoding=\"utf-8\"?><root/>"
        );
        assert_eq!(rewrite_xml_encoding("<root/>", "utf-8"), "<root/>");
    }

    #[test]
    fn convert_rewrites_html_and_fixes_mojibake() {
        let html = format!(
            "<html><head><meta charset=\"windows-1256\"></head><body>{}</body></html>",
            persian()
        );
        let bytes = enc(&html, "windows-1256");
        let conv = convert_bytes(&bytes, None, "utf-8", &ConvertOptions::default()).unwrap();
        let out = String::from_utf8(conv.bytes).unwrap();
        assert!(out.contains("<meta charset=\"utf-8\">"), "{out}");
        assert!(out.contains(&persian()));

        let fa = "سلام دنیا، این یک متن فارسی است که خراب شده است";
        let mangled = decode(fa.as_bytes(), "windows-1252").unwrap().0;
        let conv = convert_bytes(
            mangled.as_bytes(),
            None,
            "utf-8",
            &ConvertOptions::default(),
        )
        .unwrap();
        assert!(conv.detection.mojibake);
        assert_eq!(String::from_utf8(conv.bytes).unwrap(), fa);
    }

    #[test]
    fn decode_errors_and_preview() {
        // ASCII is strict-ish: high bytes become U+FFFD with had_errors.
        let (text, err) = decode(&[b'a', 0xE9, b'b'], "ascii").unwrap();
        assert_eq!(text, "a\u{FFFD}b");
        assert!(err);
        // True Latin-1 keeps the C1 control; windows-1252 gives a quote.
        assert_eq!(decode(&[0x93], "iso-8859-1").unwrap().0, "\u{0093}");
        assert_eq!(decode(&[0x93], "windows-1252").unwrap().0, "\u{201C}");
        // Invalid UTF-16 (lone surrogate, odd byte).
        let (_, err) = decode(&[0x00, 0xD8, 0x41], "utf-16le").unwrap();
        assert!(err);

        let bytes = enc(&persian(), "windows-1256");
        let p = preview(&bytes, "windows-1256", 10);
        assert_eq!(p.chars().count(), 10);
        assert_eq!(preview(&bytes, "auto", 10), p);
        assert_eq!(preview(&bytes, "bogus", 10), "");
    }

    #[test]
    fn short_samples_get_lower_confidence() {
        let long = enc(&persian(), "windows-1256");
        let short = enc("سلام دنیا", "windows-1256");
        assert!(detect(&short).confidence <= detect(&long).confidence);
        assert!(detect(&short).confidence <= 78);
    }
}
