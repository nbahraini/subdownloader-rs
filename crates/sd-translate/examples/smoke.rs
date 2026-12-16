//! Live smoke test (tiny quota): MyMemory en->fa plus LibreTranslate
//! public mirrors. Run with:
//!   cargo run -p sd-translate --example smoke

use sd_core::ProxyConfig;
use sd_translate::{
    translate_texts, LibreTranslateProvider, MyMemoryProvider, TranslateOptions,
    TranslationProvider,
};

fn main() {
    let provider = MyMemoryProvider::new(None, ProxyConfig::default());
    let texts = vec![
        "Hello my friend".to_string(),
        "Where are you going?".to_string(),
    ];
    match translate_texts(
        &provider,
        &texts,
        "en",
        "fa",
        &TranslateOptions::default(),
        &mut |done, total| println!("mymemory progress {done}/{total}"),
    ) {
        Ok(outcome) => {
            for (src, dst) in texts.iter().zip(&outcome.texts) {
                println!("mymemory en->fa: {src:?} => {dst:?}");
            }
            println!(
                "mymemory chars_used={} from_cache={} provider={}",
                outcome.chars_used, outcome.from_cache, outcome.provider
            );
        }
        Err(failure) => println!(
            "mymemory FAILED: {} partial={:?}",
            failure.message, failure.partial
        ),
    }

    for endpoint in [
        "https://libretranslate.de",
        "https://translate.argosopentech.com",
        "https://lt.vern.cc",
    ] {
        let provider = LibreTranslateProvider::new(endpoint, None, ProxyConfig::default());
        match provider.translate_chunk("Hello", "en", "fa") {
            Ok(translated) => println!("libre {endpoint} en->fa: \"Hello\" => {translated:?}"),
            Err(message) => println!("libre {endpoint} FAILED: {message}"),
        }
    }
}
