//! Análise inteira de um texto qualquer, do lexer às conferências, com o SQL dos textos conferido
//! contra o dicionário fictício. Nenhuma entrada pode derrubar o servidor.
//!
//! O primeiro byte escolhe o tipo da regra e a opção de Senior SQL 2, e o resto é a regra.
//!
//! Roda com o nightly, a partir da raiz do repositório:
//!
//! ```sh
//! cargo +nightly fuzz run validacao -- -rss_limit_mb=2048 -timeout=10 -max_len=8192
//! ```
//!
//! O corpus que o fuzzer acumula fica fora do repositório. Semeado com regras reais, ele guarda
//! pedaços delas.

#![no_main]

use std::sync::{Arc, OnceLock};

use libfuzzer_sys::fuzz_target;
use senior_lsp::builtins::Context;
use senior_lsp::dictionary::Dictionaries;
use senior_lsp::form::Inherited;
use senior_lsp::tbs::Dictionary;

fn dictionaries() -> &'static Dictionaries {
    static DICTIONARIES: OnceLock<Dictionaries> = OnceLock::new();
    DICTIONARIES.get_or_init(|| {
        let bytes = include_bytes!("../../tests/fixtures/dicionario-ficticio.tbs");
        Dictionaries {
            production: Some(Arc::new(Dictionary::read(bytes).unwrap())),
            test: None,
        }
    })
}

fuzz_target!(|data: &[u8]| {
    let Some((&options, rest)) = data.split_first() else {
        return;
    };
    let text = String::from_utf8_lossy(rest);
    let context = match options % 3 {
        0 => Context::Rule,
        1 => Context::Sgi,
        _ => Context::Report,
    };
    let mut inherited = Inherited::with_dictionaries(dictionaries().clone());
    inherited.senior_sql2 = match (options / 3) % 3 {
        0 => None,
        1 => Some(false),
        _ => Some(true),
    };
    let Ok(tree) = senior_lsp::parse(&text) else {
        return;
    };
    let symbols = senior_lsp::symbols::Symbols::build(&tree, &text);
    senior_lsp::validate::validate(&tree, &symbols, &text, context, &inherited);
});
