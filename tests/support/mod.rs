//! Busca das regras e análise de uma pasta pelo servidor e pelo `senior-lsp check`, para os
//! testes e o benchmark. Cada um usa só uma parte.
#![allow(dead_code)]

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

/// Junta todo arquivo `Rule.txt` (sem diferenciar maiúsculas) abaixo de `dir`, em ordem.
pub fn regras(dir: &Path) -> Vec<PathBuf> {
    let mut saida = Vec::new();
    coletar(dir, &mut saida);
    saida.sort();
    saida
}

fn coletar(dir: &Path, saida: &mut Vec<PathBuf>) {
    for entrada in fs::read_dir(dir).unwrap() {
        let caminho = entrada.unwrap().path();
        if caminho.is_dir() {
            if caminho.file_name().is_some_and(|n| n != ".git") {
                coletar(&caminho, saida);
            }
        } else if caminho
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case("rule.txt"))
        {
            saida.push(caminho);
        }
    }
}

/// Diagnóstico com o caminho relativo à pasta analisada e linha e coluna a partir de 1, para
/// comparar o que o servidor publica com o que o `senior-lsp check` escreve.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Diagnostico {
    pub caminho: String,
    pub linha: u64,
    pub coluna: u64,
    pub fim_linha: u64,
    pub fim_coluna: u64,
    pub codigo: String,
    /// `erro`, `aviso`, `info` ou `dica`.
    pub nivel: String,
    pub mensagem: String,
}

impl Diagnostico {
    /// `caminho:linha:coluna código`, como a lista dos erros esperados do corpus.
    pub fn chave(&self) -> String {
        format!(
            "{}:{}:{} {}",
            self.caminho, self.linha, self.coluna, self.codigo
        )
    }
}

/// Inicia o servidor na pasta com `analisar_pasta`, com o dicionário `tbs` quando há, e junta os
/// diagnósticos publicados, de todos os níveis, em ordem, com as colunas do protocolo, em UTF-16,
/// passadas para caracteres. Falha se o dicionário não carregar ou se um arquivo ficar fora da
/// análise. Devolve também quantos arquivos receberam diagnósticos.
pub fn diagnosticos_pelo_lsp(raiz: &Path, tbs: Option<&Path>) -> (usize, Vec<Diagnostico>) {
    use std::io::BufReader;
    use std::process::{Command, Stdio};
    // O stderr vai para um arquivo, que não enche como um pipe que ninguém lê durante a análise.
    let log = std::env::temp_dir().join(format!(
        "senior-lsp-analise-{}-{}.log",
        std::process::id(),
        CONTADOR.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let mut child = Command::new(env!("CARGO_BIN_EXE_senior-lsp"))
        .env_remove("SENIOR_LSP_TBS_PRODUCAO")
        .env_remove("SENIOR_LSP_TBS_TESTE")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(fs::File::create(&log).unwrap())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let raiz = std::path::absolute(raiz).unwrap();
    let uri = senior_lsp::form::uri_from_path(&raiz);
    let mut opcoes = serde_json::json!({ "analisar_pasta": true });
    if let Some(tbs) = tbs {
        opcoes["tbs_producao"] = tbs.display().to_string().into();
    }
    enviar(
        &mut stdin,
        serde_json::json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "capabilities": {}, "initializationOptions": opcoes,
            "workspaceFolders": [{ "uri": uri, "name": "pasta" }] } }),
    );
    receber(&mut stdout);
    enviar(
        &mut stdin,
        serde_json::json!({ "jsonrpc": "2.0", "method": "initialized", "params": {} }),
    );
    // O servidor analisa a pasta antes de ler o shutdown, então a resposta vem depois de tudo.
    enviar(
        &mut stdin,
        serde_json::json!({ "jsonrpc": "2.0", "id": 2, "method": "shutdown" }),
    );
    let (mut arquivos, mut achados, mut fora) = (BTreeSet::new(), Vec::new(), Vec::new());
    loop {
        let mensagem = receber(&mut stdout);
        if mensagem["id"] == 2 {
            break;
        }
        let texto = mensagem["params"]["message"].as_str().unwrap_or("");
        if mensagem["method"] == "window/logMessage" && texto.contains("ficou fora da análise") {
            fora.push(texto.to_owned());
        }
        if mensagem["method"] != "textDocument/publishDiagnostics" {
            continue;
        }
        let params = &mensagem["params"];
        let caminho = senior_lsp::form::path_from_uri(params["uri"].as_str().unwrap()).unwrap();
        let relativo = caminho
            .strip_prefix(&raiz)
            .unwrap_or(&caminho)
            .display()
            .to_string()
            .replace('\\', "/");
        let diagnosticos = params["diagnostics"].as_array().unwrap();
        if !diagnosticos.is_empty() {
            arquivos.insert(relativo.clone());
        }
        // O texto só é lido se tiver diagnóstico. A regra em cp1252 não é UTF-8 e não tem
        // caractere fora do BMP, que é o único que muda a contagem.
        let texto = (!diagnosticos.is_empty())
            .then(|| String::from_utf8(fs::read(&caminho).unwrap()).unwrap_or_default());
        let linhas: Vec<&str> = texto.as_deref().unwrap_or("").lines().collect();
        for d in diagnosticos {
            let ponta = |ponta: &str| {
                let linha = d["range"][ponta]["line"].as_u64().unwrap();
                let utf16 = d["range"][ponta]["character"].as_u64().unwrap() as usize;
                let texto = linhas.get(linha as usize).copied().unwrap_or("");
                let (mut unidades, mut caracteres) = (0, 0);
                for c in texto.chars() {
                    if unidades >= utf16 {
                        break;
                    }
                    unidades += c.len_utf16();
                    caracteres += 1;
                }
                (
                    linha + 1,
                    (caracteres + utf16.saturating_sub(unidades)) as u64 + 1,
                )
            };
            let ((linha, coluna), (fim_linha, fim_coluna)) = (ponta("start"), ponta("end"));
            achados.push(Diagnostico {
                caminho: relativo.clone(),
                linha,
                coluna,
                fim_linha,
                fim_coluna,
                codigo: d["code"].as_str().unwrap_or("-").to_owned(),
                nivel: match d["severity"].as_u64() {
                    Some(1) => "erro",
                    Some(3) => "info",
                    Some(4) => "dica",
                    _ => "aviso",
                }
                .to_owned(),
                mensagem: d["message"].as_str().unwrap_or("").to_owned(),
            });
        }
    }
    enviar(
        &mut stdin,
        serde_json::json!({ "jsonrpc": "2.0", "method": "exit" }),
    );
    assert!(child.wait().unwrap().success());
    let stderr = fs::read_to_string(&log).unwrap_or_default();
    fs::remove_file(&log).unwrap();
    assert!(
        fora.is_empty(),
        "arquivos fora da análise:\n{}",
        fora.join("\n")
    );
    if let Some(tbs) = tbs {
        let carregado = format!("senior-lsp: dicionário {} com ", tbs.display());
        assert!(
            stderr.lines().any(|l| l.starts_with(&carregado)),
            "o dicionário {} não carregou:\n{stderr}",
            tbs.display()
        );
    }
    achados.sort();
    (arquivos.len(), achados)
}

static CONTADOR: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Roda o `senior-lsp check` na pasta, com o dicionário `tbs` quando há, e lê os diagnósticos
/// de todos os níveis da saída em JSON, em ordem. Devolve também o código de saída.
pub fn diagnosticos_pelo_check(raiz: &Path, tbs: Option<&Path>) -> (i32, Vec<Diagnostico>) {
    let mut comando = std::process::Command::new(env!("CARGO_BIN_EXE_senior-lsp"));
    comando
        .env_remove("SENIOR_LSP_TBS_PRODUCAO")
        .env_remove("SENIOR_LSP_TBS_TESTE")
        .current_dir(std::path::absolute(raiz).unwrap())
        .args(["check", "--formato", "json", "--nivel", "dica"]);
    if let Some(tbs) = tbs {
        comando.arg("--tbs").arg(tbs);
    }
    let saida = comando.output().unwrap();
    let json: serde_json::Value = serde_json::from_slice(&saida.stdout).unwrap();
    let mut achados = Vec::new();
    for arquivo in json["arquivos"].as_array().unwrap() {
        for d in arquivo["diagnosticos"].as_array().unwrap() {
            let numero = |ponta: &str, campo: &str| d[ponta][campo].as_u64().unwrap();
            achados.push(Diagnostico {
                caminho: arquivo["caminho"].as_str().unwrap().replace('\\', "/"),
                linha: numero("inicio", "linha"),
                coluna: numero("inicio", "coluna"),
                fim_linha: numero("fim", "linha"),
                fim_coluna: numero("fim", "coluna"),
                codigo: d["codigo"].as_str().unwrap().to_owned(),
                nivel: d["nivel"].as_str().unwrap().to_owned(),
                mensagem: d["mensagem"].as_str().unwrap().to_owned(),
            });
        }
    }
    achados.sort();
    (saida.status.code().unwrap_or(-1), achados)
}

fn enviar(stdin: &mut impl std::io::Write, mensagem: serde_json::Value) {
    let corpo = mensagem.to_string();
    write!(stdin, "Content-Length: {}\r\n\r\n{corpo}", corpo.len()).unwrap();
    stdin.flush().unwrap();
}

fn receber(stdout: &mut impl std::io::BufRead) -> serde_json::Value {
    let mut tamanho = 0;
    loop {
        let mut linha = String::new();
        stdout.read_line(&mut linha).unwrap();
        assert!(!linha.is_empty(), "o servidor fechou o stdout");
        let linha = linha.trim_end();
        if linha.is_empty() {
            break;
        }
        if let Some((nome, valor)) = linha.split_once(':')
            && nome.eq_ignore_ascii_case("Content-Length")
        {
            tamanho = valor.trim().parse().unwrap();
        }
    }
    let mut corpo = vec![0; tamanho];
    stdout.read_exact(&mut corpo).unwrap();
    serde_json::from_slice(&corpo).unwrap()
}
