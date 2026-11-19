//! Formatação de um texto qualquer. O resultado só pode mudar espaço e tabulação, e formatar de
//! novo não muda mais nada. O formatar ao digitar, numa posição tirada da entrada, também só pode
//! trocar o recuo.
//!
//! O primeiro byte escolhe o recuo (tamanho da tabulação e espaço ou tabulação), o segundo a
//! posição e o caractere digitados, e o resto é a regra.
//!
//! ```sh
//! cargo +nightly fuzz run formatacao -- -rss_limit_mb=2048 -timeout=10 -max_len=8192
//! ```

#![no_main]

use libfuzzer_sys::fuzz_target;
use senior_lsp::format::{Edit, Indent};
use text_size::TextSize;

fn apply(text: &str, edits: &[Edit]) -> String {
    let mut edits = edits.to_vec();
    edits.sort_by_key(|e| std::cmp::Reverse(e.range.start()));
    let mut out = text.to_owned();
    for edit in edits {
        let range = usize::from(edit.range.start())..usize::from(edit.range.end());
        out.replace_range(range, &edit.new_text);
    }
    out
}

fn without_spaces(text: &str) -> String {
    text.chars().filter(|c| !matches!(c, ' ' | '\t')).collect()
}

fuzz_target!(|data: &[u8]| {
    let [style, at, rest @ ..] = data else {
        return;
    };
    let text = String::from_utf8_lossy(rest);
    let indent = Indent {
        tab_size: u32::from(style & 7),
        spaces: style & 8 == 0,
    };
    let Ok(tree) = senior_lsp::parse(&text) else {
        return;
    };

    if let Some(edits) = senior_lsp::format::format(&text, &tree, indent, None) {
        let formatted = apply(&text, &edits);
        assert_eq!(without_spaces(&formatted), without_spaces(&text));
        let again = senior_lsp::parse(&formatted).unwrap();
        let edits = senior_lsp::format::format(&formatted, &again, indent, None)
            .expect("o texto formatado deixou de ser formatável");
        assert!(edits.is_empty(), "formatar de novo mudou {edits:?}");
    }

    // A posição vem do editor, sempre no começo de uma letra.
    let mut offset = usize::from(*at) * text.len() / 255;
    while !text.is_char_boundary(offset) {
        offset -= 1;
    }
    let typed = ["}", "\n", "m"][usize::from(*at) % 3];
    let offset = TextSize::new(offset as u32);
    if let Some(edits) = senior_lsp::format::on_type(&text, &tree, indent, offset, typed) {
        let changed = apply(&text, &edits);
        assert_eq!(without_spaces(&changed), without_spaces(&text));
    }
});
