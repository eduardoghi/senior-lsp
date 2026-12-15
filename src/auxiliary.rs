//! Leitura dos arquivos que montam o contexto de outro, como as regras de um formulário SGI, os
//! JSON e as regras separadas de um modelo, as opções da regra e o `Port.json` dos web services.
//!
//! A análise segue sem o arquivo que não pôde ser lido, como o servidor sempre fez. O arquivo que
//! não existe é o caso normal e não conta. O que existe e não pôde ser lido ou decodificado fica
//! registrado na thread, para quem pediu a análise com [`collecting`] saber que o contexto ficou
//! incompleto. Fora do [`collecting`], o registro não guarda nada.

use std::cell::RefCell;
use std::path::{Path, PathBuf};

/// Arquivo ou pasta que não pôde ser lido e o motivo.
pub type Failure = (PathBuf, String);

thread_local! {
    static FAILURES: RefCell<Option<Vec<Failure>>> = const { RefCell::new(None) };
}

/// Roda `f` registrando as falhas de leitura dos arquivos auxiliares, e devolve as falhas junto.
/// Um arquivo que falhou duas vezes aparece uma.
pub fn collecting<T>(f: impl FnOnce() -> T) -> (T, Vec<Failure>) {
    let before = FAILURES.with_borrow_mut(|failures| failures.replace(Vec::new()));
    // Devolve o estado de antes também quando `f` dá pânico, para o registro não ficar ligado.
    struct Restore(Option<Option<Vec<Failure>>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            if let Some(before) = self.0.take() {
                FAILURES.with_borrow_mut(|failures| *failures = before);
            }
        }
    }
    let mut restore = Restore(Some(before));
    let value = f();
    let before = restore.0.take().unwrap_or_default();
    let failures = FAILURES.with_borrow_mut(|failures| std::mem::replace(failures, before));
    (value, failures.unwrap_or_default())
}

/// Registra a falha, se a thread está registrando.
pub(crate) fn failed(path: &Path, reason: impl std::fmt::Display) {
    FAILURES.with_borrow_mut(|failures| {
        if let Some(failures) = failures
            && !failures.iter().any(|(p, _)| p == path)
        {
            failures.push((path.to_path_buf(), reason.to_string()));
        }
    });
}

/// Bytes do arquivo. `None` quando ele não existe ou não pôde ser lido, e só a segunda conta.
pub(crate) fn bytes(path: &Path) -> Option<Vec<u8>> {
    match std::fs::read(path) {
        Ok(bytes) => Some(bytes),
        Err(e) => {
            if e.kind() != std::io::ErrorKind::NotFound {
                failed(path, e);
            }
            None
        }
    }
}

/// Texto da regra, em cp1252.
pub(crate) fn rule(path: &Path) -> Option<String> {
    let bytes = bytes(path)?;
    let text = crate::cp1252::decode(&bytes);
    if text.is_none() {
        failed(path, UNDECODABLE);
    }
    text
}

/// Texto do JSON, em UTF-8 e, se não for, em cp1252.
pub(crate) fn json(path: &Path) -> Option<String> {
    let bytes = bytes(path)?;
    let text = match String::from_utf8(bytes) {
        Ok(text) => Some(text),
        Err(e) => crate::cp1252::decode(e.as_bytes()),
    };
    if text.is_none() {
        failed(path, UNDECODABLE);
    }
    text
}

/// Texto do JSON que quem chama lê sem um parser de JSON, e que segue mesmo com a sintaxe errada.
/// A sintaxe é conferida para a falha ficar registrada.
pub(crate) fn json_text(path: &Path) -> Option<String> {
    let text = json(path)?;
    json_syntax(path, &text);
    Some(text)
}

/// Registra a falha quando o texto do JSON de `path`, já lido, tem a sintaxe errada.
pub(crate) fn json_syntax(path: &Path, text: &str) {
    let body = text.strip_prefix('\u{feff}').unwrap_or(text);
    if let Err(e) = serde_json::from_str::<serde::de::IgnoredAny>(&exported(body)) {
        failed(path, format!("JSON inválido, {e}"));
    }
}

/// O JSON com os caracteres de controle que a exportação do ERP grava sem escape dentro dos textos
/// trocados por espaço, sem mudar a posição do resto. São só dois. O DC1 (U+0011) fecha o
/// `database_id` dos modelos, e o NUL é o texto inteiro de um `val_str` vazio (`"␀"`). Qualquer
/// outro caractere de controle dentro das aspas, o DC1 fora delas e o NUL fora desse caso continuam
/// sendo erro de sintaxe.
fn exported(body: &str) -> std::borrow::Cow<'_, str> {
    if !body.contains(['\0', '\u{11}']) {
        return body.into();
    }
    let mut out = String::with_capacity(body.len());
    // Posição da aspa que abriu o texto em que se está, e se o caractere anterior foi a barra.
    let mut open: Option<usize> = None;
    let mut escaped = false;
    for (i, c) in body.char_indices() {
        let tolerated = match open {
            None => {
                if c == '"' {
                    open = Some(i);
                }
                false
            }
            Some(_) if escaped => {
                escaped = false;
                false
            }
            Some(start) => match c {
                '\\' => {
                    escaped = true;
                    false
                }
                '"' => {
                    open = None;
                    false
                }
                '\u{11}' => true,
                '\0' => i == start + 1 && body[i + 1..].starts_with('"'),
                _ => false,
            },
        };
        out.push(if tolerated { ' ' } else { c });
    }
    out.into()
}

/// O JSON lido e interpretado.
pub(crate) fn json_value(path: &Path) -> Option<serde_json::Value> {
    let value = serde_json::from_str(&json(path)?);
    if let Err(e) = &value {
        failed(path, format!("JSON inválido, {e}"));
    }
    value.ok()
}

/// Entradas da pasta. Vazio quando ela não existe ou não pôde ser lida, e só a segunda conta.
pub(crate) fn entries(dir: &Path) -> Vec<std::fs::DirEntry> {
    let read = match std::fs::read_dir(dir) {
        Ok(read) => read,
        Err(e) => {
            if e.kind() != std::io::ErrorKind::NotFound {
                failed(dir, e);
            }
            return Vec::new();
        }
    };
    let mut out = Vec::new();
    for entry in read {
        match entry {
            Ok(entry) => out.push(entry),
            Err(e) => failed(dir, e),
        }
    }
    out
}

const UNDECODABLE: &str = "o texto tem bytes que o cp1252 não usa";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registra_so_dentro_do_collecting_e_uma_vez_por_arquivo() {
        let path = Path::new("/a/b");
        failed(path, "fora");
        let ((), failures) = collecting(|| {
            failed(path, "um");
            failed(path, "dois");
            failed(Path::new("/c"), "três");
        });
        assert_eq!(
            failures,
            [
                (PathBuf::from("/a/b"), "um".to_owned()),
                (PathBuf::from("/c"), "três".to_owned())
            ]
        );
        let ((), depois) = collecting(|| ());
        assert!(depois.is_empty());
        failed(path, "fora de novo");
        assert!(FAILURES.with_borrow(Option::is_none));
    }

    #[test]
    fn collecting_dentro_de_outro_e_com_panico() {
        let ((), fora) = collecting(|| {
            failed(Path::new("/x"), "x");
            let ((), dentro) = collecting(|| failed(Path::new("/y"), "y"));
            assert_eq!(dentro.len(), 1);
            let panico = std::panic::catch_unwind(|| collecting(|| panic!("teste")));
            assert!(panico.is_err());
            failed(Path::new("/z"), "z");
        });
        let paths: Vec<_> = fora.iter().map(|(p, _)| p.clone()).collect();
        assert_eq!(paths, [PathBuf::from("/x"), PathBuf::from("/z")]);
        assert!(FAILURES.with_borrow(Option::is_none));
    }

    #[test]
    fn arquivo_que_nao_existe_nao_conta() {
        let dir = std::env::temp_dir().join(format!("senior-lsp-auxiliar-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let ruim = dir.join("ruim.txt");
        std::fs::write(&ruim, b"a\x81").unwrap();
        let json = dir.join("ruim.json");
        std::fs::write(&json, "{ x").unwrap();
        let utf8 = dir.join("ok.json");
        std::fs::write(&utf8, "{\"a\": \"ç\"}").unwrap();
        let (lidos, failures) = collecting(|| {
            (
                rule(&dir.join("falta.txt")),
                bytes(&dir.join("falta")),
                entries(&dir.join("falta")).len(),
                rule(&ruim),
                json_value(&json),
                json_value(&utf8),
                entries(&dir).len(),
                // Pasta no lugar do arquivo, que existe e não dá para ler.
                bytes(&dir),
            )
        });
        assert_eq!(lidos.0, None);
        assert_eq!(lidos.1, None);
        assert_eq!(lidos.2, 0);
        assert_eq!(lidos.3, None);
        assert_eq!(lidos.4, None);
        assert_eq!(lidos.5, Some(serde_json::json!({"a": "ç"})));
        assert_eq!(lidos.6, 3);
        assert_eq!(lidos.7, None);
        let reasons: Vec<_> = failures
            .iter()
            .map(|(p, r)| {
                (
                    p.file_name().unwrap().to_string_lossy().into_owned(),
                    r.clone(),
                )
            })
            .collect();
        assert_eq!(reasons.len(), 3, "{reasons:?}");
        assert_eq!(reasons[0], ("ruim.txt".to_owned(), UNDECODABLE.to_owned()));
        assert!(reasons[1].0 == "ruim.json" && reasons[1].1.starts_with("JSON inválido, "));
        assert_eq!(reasons[2].0, dir.file_name().unwrap().to_string_lossy());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

#[cfg(test)]
mod json_tests {
    use super::*;

    #[test]
    fn json_com_sintaxe_errada_segue_e_fica_registrado() {
        let dir = std::env::temp_dir().join(format!("senior-lsp-sintaxe-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let quebrado = dir.join("quebrado.json");
        std::fs::write(&quebrado, "{ \"a\": ").unwrap();
        let bom = dir.join("bom.json");
        std::fs::write(&bom, "\u{feff}{ \"a\": 1 }").unwrap();
        // Os dois caracteres de controle que a exportação grava, com quebra de linha e tabulação
        // fora das aspas.
        let controle = dir.join("controle.json");
        std::fs::write(
            &controle,
            "{\r\n\t\"database_id\": \"abc\u{11}\",\n\t\"val_str\": \"\0\"\n}",
        )
        .unwrap();
        let (textos, failures) =
            collecting(|| (json_text(&quebrado), json_text(&bom), json_text(&controle)));
        assert!(textos.2.is_some());
        // O texto vem mesmo com a sintaxe errada, e o BOM não conta como erro.
        assert_eq!(textos.0.as_deref(), Some("{ \"a\": "));
        assert_eq!(textos.1.as_deref(), Some("\u{feff}{ \"a\": 1 }"));
        assert_eq!(failures.len(), 1, "{failures:?}");
        assert_eq!(failures[0].0, quebrado);
        assert!(failures[0].1.starts_with("JSON inválido, "));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn so_os_caracteres_de_controle_da_exportacao() {
        let valido =
            |text: &str| serde_json::from_str::<serde::de::IgnoredAny>(&exported(text)).is_ok();
        assert!(valido("{\"database_id\": \"x\u{11}\"}"));
        assert!(valido("{\"val_str\": \"\0\"}"));
        assert!(valido("[\"a\u{11}b\", \"\0\", \"\\\"\u{11}\"]"));
        // A troca não muda a posição do resto.
        assert_eq!(exported("[\"\0\", \"é\u{11}\"]"), "[\" \", \"é \"]");
        assert_eq!(exported("[1]"), "[1]");
        // NUL fora do texto vazio, no meio de um texto, depois da barra ou fora das aspas.
        assert!(!valido("{\"a\": \"x\0\"}"));
        assert!(!valido("{\"a\": \"\0x\"}"));
        assert!(!valido("{\"a\": \"\0\0\"}"));
        assert!(!valido("{\"a\": \"\\\0\"}"));
        assert!(!valido("{\"a\": 1\0}"));
        assert!(!valido("\0{}"));
        // DC1 fora das aspas e outros caracteres de controle dentro delas.
        assert!(!valido("{\"a\": 1\u{11}}"));
        assert!(!valido("{\"a\": \"x\ty\"}"));
        assert!(!valido("{\"a\": \"x\ny\"}"));
        assert!(!valido("{\"a\": \"x\u{1}\"}"));
        assert!(!valido("{\"a\": \"x\u{1}\0\"}"));
    }
}
