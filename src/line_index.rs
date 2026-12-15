//! Conversão de posição em bytes para linha e coluna.
//!
//! Os tokens e a árvore guardam posições em bytes de UTF-8. O protocolo dos editores usa linha e
//! coluna, e a coluna é contada em UTF-16 por padrão ou em bytes de UTF-8 quando o editor aceita.
//! A checagem pela linha de comando conta a coluna em caracteres (UTF-32).

use text_size::TextSize;

/// Como a coluna é contada.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColumnEncoding {
    Utf8,
    Utf16,
    /// Um por caractere, como a coluna que uma pessoa conta.
    Utf32,
}

/// Linha e coluna, as duas a partir de zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineCol {
    pub line: u32,
    pub col: u32,
}

/// Começo de cada linha de um texto. Quebra de linha é `\n`, `\r\n` ou `\r` sozinho, como no
/// compilador.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineIndex {
    line_starts: Vec<TextSize>,
}

impl LineIndex {
    pub fn new(text: &str) -> LineIndex {
        let bytes = text.as_bytes();
        let mut line_starts = vec![TextSize::new(0)];
        // Posição do `\n` de um `\r\n` que já contou como uma quebra só.
        let mut counted = usize::MAX;
        // O índice é montado a cada tecla, e a busca do `memchr` acha as quebras vários bytes por
        // vez, em vez de olhar um por um.
        for i in memchr::memchr2_iter(b'\n', b'\r', bytes) {
            if i == counted {
                continue;
            }
            if bytes[i] == b'\r' && bytes.get(i + 1) == Some(&b'\n') {
                counted = i + 1;
                line_starts.push(TextSize::new(i as u32 + 2));
            } else {
                line_starts.push(TextSize::new(i as u32 + 1));
            }
        }
        LineIndex { line_starts }
    }

    /// Linha e coluna de `offset`, que tem que ser uma fronteira de caractere de `text`.
    pub fn line_col(&self, text: &str, offset: TextSize, encoding: ColumnEncoding) -> LineCol {
        let line = self.line_starts.partition_point(|&start| start <= offset) - 1;
        let start = usize::from(self.line_starts[line]);
        let prefix = &text[start..usize::from(offset)];
        let col = match encoding {
            ColumnEncoding::Utf8 => prefix.len(),
            // Texto ASCII tem a mesma contagem em UTF-8 e UTF-16, e quase toda linha de
            // regra é ASCII.
            ColumnEncoding::Utf16 if prefix.is_ascii() => prefix.len(),
            ColumnEncoding::Utf16 => prefix.encode_utf16().count(),
            ColumnEncoding::Utf32 => prefix.chars().count(),
        };
        LineCol {
            line: line as u32,
            col: col as u32,
        }
    }

    /// Posição em bytes da linha e coluna do editor. Coluna depois do fim da linha fica no fim
    /// dela, e linha depois da última fica no fim do texto, como o protocolo pede.
    pub fn offset(&self, text: &str, lc: LineCol, encoding: ColumnEncoding) -> TextSize {
        let Some(&start) = self.line_starts.get(lc.line as usize) else {
            return TextSize::of(text);
        };
        let start = usize::from(start);
        let end = self
            .line_starts
            .get(lc.line as usize + 1)
            .map_or(text.len(), |&e| usize::from(e));
        let line = text[start..end].trim_end_matches(['\r', '\n']);
        let mut col = lc.col as usize;
        let mut bytes = 0;
        for ch in line.chars() {
            let width = match encoding {
                ColumnEncoding::Utf8 => ch.len_utf8(),
                ColumnEncoding::Utf16 => ch.len_utf16(),
                ColumnEncoding::Utf32 => 1,
            };
            if col < width {
                break;
            }
            col -= width;
            bytes += ch.len_utf8();
        }
        TextSize::new((start + bytes) as u32)
    }

    /// Começo de cada linha, em ordem.
    pub fn starts(&self) -> &[TextSize] {
        &self.line_starts
    }

    pub fn line_count(&self) -> usize {
        self.line_starts.len()
    }

    /// Linha, a partir de zero, que contém `offset`.
    pub fn line_of(&self, offset: TextSize) -> usize {
        self.line_starts.partition_point(|&start| start <= offset) - 1
    }

    /// Posição em bytes do começo da linha, ou o fim do texto para a linha depois da última.
    pub fn line_start(&self, line: usize, text: &str) -> TextSize {
        self.line_starts
            .get(line)
            .copied()
            .unwrap_or_else(|| TextSize::of(text))
    }
}

/// Largura de um trecho na contagem de coluna do editor.
pub fn width(text: &str, encoding: ColumnEncoding) -> u32 {
    let n = match encoding {
        ColumnEncoding::Utf8 => text.len(),
        ColumnEncoding::Utf16 if text.is_ascii() => text.len(),
        ColumnEncoding::Utf16 => text.encode_utf16().count(),
        ColumnEncoding::Utf32 => text.chars().count(),
    };
    n as u32
}

/// Linha e coluna de posições em ordem crescente, sem a busca do [`LineIndex::line_col`] em
/// cada uma. A coluna é somada desde a posição anterior, então uma posição menor que a anterior
/// dá resultado errado.
pub struct LineCursor<'a> {
    text: &'a str,
    index: &'a LineIndex,
    encoding: ColumnEncoding,
    line: usize,
    /// Começo da linha seguinte, ou `usize::MAX` na última.
    next: usize,
    at: usize,
    col: u32,
}

impl<'a> LineCursor<'a> {
    pub fn new(text: &'a str, index: &'a LineIndex, encoding: ColumnEncoding) -> LineCursor<'a> {
        let mut cursor = LineCursor {
            text,
            index,
            encoding,
            line: 0,
            next: 0,
            at: 0,
            col: 0,
        };
        cursor.next = cursor.start_of(1);
        cursor
    }

    fn start_of(&self, line: usize) -> usize {
        self.index
            .line_starts
            .get(line)
            .map_or(usize::MAX, |&s| usize::from(s))
    }

    /// O mesmo que o [`LineIndex::line_col`] de `offset`.
    pub fn line_col(&mut self, offset: TextSize) -> LineCol {
        let offset = usize::from(offset);
        while offset >= self.next {
            self.line += 1;
            self.at = self.next;
            self.col = 0;
            self.next = self.start_of(self.line + 1);
        }
        self.col += width(&self.text[self.at..offset], self.encoding);
        self.at = offset;
        LineCol {
            line: self.line as u32,
            col: self.col,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ColumnEncoding::{Utf8, Utf16, Utf32};

    #[test]
    fn o_cursor_da_o_mesmo_que_a_busca() {
        for text in ["", "abc", "a\nb\r\nc\rd\n", "ação 😀 x\r\nçé\n\n😀😀 fim"] {
            let index = LineIndex::new(text);
            for encoding in [Utf8, Utf16, Utf32] {
                let mut cursor = LineCursor::new(text, &index, encoding);
                for (offset, _) in text.char_indices().chain([(text.len(), ' ')]) {
                    let offset = TextSize::new(offset as u32);
                    assert_eq!(
                        cursor.line_col(offset),
                        index.line_col(text, offset, encoding),
                        "{text:?} {offset:?} {encoding:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn comeco_das_linhas_com_as_quebras_misturadas() {
        let starts = |text: &str| -> Vec<u32> {
            let index = LineIndex::new(text);
            (0..index.line_count())
                .map(|line| index.line_start(line, text).into())
                .collect()
        };
        assert_eq!(starts(""), [0]);
        assert_eq!(starts("\n"), [0, 1]);
        assert_eq!(starts("\r"), [0, 1]);
        assert_eq!(starts("\r\n"), [0, 2]);
        // O `\n` depois de um `\r\n` é outra quebra, e o `\r` antes de um `\r\n` também.
        assert_eq!(starts("\r\n\n"), [0, 2, 3]);
        assert_eq!(starts("\r\r\n"), [0, 1, 3]);
        assert_eq!(starts("\n\r"), [0, 1, 2]);
        assert_eq!(starts("a\r\n\r\nb\rc\n\nd\r"), [0, 3, 5, 7, 9, 10, 12]);
        // Quebras longe uma da outra e no fim de um texto comprido, com acento no meio.
        let long = format!(
            "{}\r\n{}é\n{}\r",
            "a".repeat(100),
            "b".repeat(70),
            "c".repeat(33)
        );
        assert_eq!(starts(&long), [0, 102, 175, 209]);
    }

    fn lc(text: &str, offset: u32, encoding: ColumnEncoding) -> (u32, u32) {
        let p = LineIndex::new(text).line_col(text, TextSize::new(offset), encoding);
        (p.line, p.col)
    }

    #[test]
    fn quebras_de_linha() {
        let text = "a\nb\r\nc\rd";
        assert_eq!(LineIndex::new(text).line_count(), 4);
        assert_eq!(lc(text, 0, Utf16), (0, 0));
        assert_eq!(lc(text, 2, Utf16), (1, 0));
        assert_eq!(lc(text, 5, Utf16), (2, 0));
        assert_eq!(lc(text, 7, Utf16), (3, 0));
        // O \r de um \r\n ainda é da linha de cima.
        assert_eq!(lc(text, 3, Utf16), (1, 1));
    }

    #[test]
    fn linha_de_uma_posicao_e_comeco_da_linha() {
        let text = "a\nbc\r\nd";
        let index = LineIndex::new(text);
        assert_eq!(index.line_of(TextSize::new(0)), 0);
        assert_eq!(index.line_of(TextSize::new(3)), 1);
        assert_eq!(index.line_of(TextSize::new(7)), 2);
        assert_eq!(index.line_start(1, text), TextSize::new(2));
        assert_eq!(index.line_start(2, text), TextSize::new(6));
        assert_eq!(index.line_start(3, text), TextSize::of(text));
    }

    #[test]
    fn acento_e_emoji() {
        let text = "x = 'é';\n\"😀\" #";
        // `é` ocupa 2 bytes e 1 unidade de UTF-16.
        assert_eq!(lc(text, 7, Utf8), (0, 7));
        assert_eq!(lc(text, 7, Utf16), (0, 6));
        // O emoji ocupa 4 bytes e 2 unidades de UTF-16. O offset 17 é o `#`.
        assert_eq!(lc(text, 17, Utf8), (1, 7));
        assert_eq!(lc(text, 17, Utf16), (1, 5));
        // Em caracteres, `é` e o emoji contam um cada.
        assert_eq!(lc(text, 7, Utf32), (0, 6));
        assert_eq!(lc(text, 17, Utf32), (1, 4));
        assert_eq!(width("ação😀", Utf32), 5);
        assert_eq!(width("ação😀", Utf16), 6);
    }

    #[test]
    fn offset_volta_da_linha_e_coluna() {
        let text = "x = 'é';\r\n\"😀\" #\nfim";
        let index = LineIndex::new(text);
        let off = |line, col, enc| u32::from(index.offset(text, LineCol { line, col }, enc));
        assert_eq!(off(0, 6, Utf16), 7);
        assert_eq!(off(0, 7, Utf8), 7);
        assert_eq!(off(1, 5, Utf16), 18);
        assert_eq!(off(1, 7, Utf8), 18);
        assert_eq!(off(1, 4, Utf32), 18);
        assert_eq!(off(0, 6, Utf32), 7);
        // Coluna no meio do emoji fica antes dele, coluna além da linha fica no fim dela.
        assert_eq!(off(1, 2, Utf16), 12);
        assert_eq!(off(0, 99, Utf16), 9);
        assert_eq!(off(9, 0, Utf16), text.len() as u32);
    }

    #[test]
    fn linha_vazia_e_fim_do_texto() {
        let text = "a\n\n";
        assert_eq!(lc(text, 2, Utf16), (1, 0));
        assert_eq!(lc(text, 3, Utf16), (2, 0));
        assert_eq!(lc("", 0, Utf16), (0, 0));
        assert_eq!(lc("abc", 3, Utf16), (0, 3));
    }
}
