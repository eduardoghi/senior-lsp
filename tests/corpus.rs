//! Roda o lexer e o parser em todas as regras de uma pasta.
//!
//! O teste procura todo arquivo `Rule.txt` abaixo da pasta em `SENIOR_CORPUS`, em cp1252, e
//! espera que nenhum tenha erro de lexer ou de parser nem trecho que o parser não entendeu. Use
//! regras que compilam no ERP, assim qualquer erro é do lexer ou do parser. Para rodar:
//!
//! ```sh
//! SENIOR_CORPUS=/caminho/das/regras cargo test --release --test corpus -- --ignored --nocapture
//! ```
//!
//! O `diagnosticos_do_corpus` analisa a exportação inteira pelo servidor, como o editor com
//! `analisar_pasta`, e confere os erros de todas as conferências. Ele precisa que `SENIOR_CORPUS`
//! seja a pasta da exportação, com Regras, Formulários SGI, Web Services e Modelos, porque é pela
//! pasta que o servidor escolhe o tipo de cada regra. Com `SENIOR_TBS` apontando para um
//! `sapiens.tbs`, a análise roda também com esse dicionário de dados, que liga a conferência dos
//! campos e das tabelas. Sem `SENIOR_CORPUS_ESPERADOS`, nenhum erro passa. Com ele, os erros têm de
//! ser exatamente os do arquivo, uma linha `modo caminho:linha:coluna código` por erro, com o modo
//! `sem-dicionario` ou `dicionario`. Cada modo é conferido só contra as próprias linhas, então o
//! erro esperado num não cobre o outro, e a lista com linhas `dicionario` exige `SENIOR_TBS`. O
//! arquivo fica junto do corpus, fora do repositório, e lista só erros confirmados no ERP, como o
//! campo que saiu do dicionário e a regra ainda usa. O teste também falha quando o dicionário não
//! carrega ou quando um arquivo fica fora da análise por erro interno, que sumiriam com os erros.

use std::collections::BTreeSet;
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};

mod support;

use std::fs;
use std::path::Path;

use senior_lsp::{Element, SyntaxKind, Tree};

#[test]
#[ignore = "precisa de SENIOR_CORPUS apontando para uma pasta com regras"]
fn regras_do_corpus_sem_erro() {
    let raiz =
        std::env::var_os("SENIOR_CORPUS").expect("defina SENIOR_CORPUS com o caminho das regras");
    let arquivos = support::regras(Path::new(&raiz));
    assert!(!arquivos.is_empty(), "nenhum Rule.txt em {raiz:?}");

    let mut sem_decodificar = Vec::new();
    let mut falhas = Vec::new();
    let (mut tokens, mut nos) = (0, 0);
    for caminho in &arquivos {
        let bytes = fs::read(caminho).unwrap();
        let Some(texto) = senior_lsp::cp1252::decode(&bytes) else {
            sem_decodificar.push(caminho.display().to_string());
            continue;
        };
        let tree = senior_lsp::parse(&texto).unwrap();
        tokens += tree.tokens().len();

        let linha = |inicio: usize| texto[..inicio].matches('\n').count() + 1;
        for erro in tree.tokens().errors() {
            let l = linha(erro.range.start().into());
            falhas.push(format!("{}:{l}: lexer {:?}", caminho.display(), erro.kind));
        }
        for erro in tree.errors() {
            let l = linha(erro.range.start().into());
            falhas.push(format!("{}:{l}: parser {:?}", caminho.display(), erro.kind));
        }

        let (reconstruido, contagem, nos_de_erro) = percorrer(&tree, &texto);
        nos += contagem;
        if reconstruido != texto {
            falhas.push(format!("{}: a reconstrução diverge", caminho.display()));
        }
        for inicio in nos_de_erro {
            let l = linha(inicio);
            falhas.push(format!("{}:{l}: trecho não entendido", caminho.display()));
        }
    }

    eprintln!(
        "{} arquivos, {} lidos, {} sem decodificar, {tokens} tokens, {nos} nós",
        arquivos.len(),
        arquivos.len() - sem_decodificar.len(),
        sem_decodificar.len(),
    );
    assert!(
        sem_decodificar.is_empty(),
        "fora do cp1252:\n{}",
        sem_decodificar.join("\n")
    );
    assert!(
        falhas.is_empty(),
        "{} falhas, as primeiras:\n{}",
        falhas.len(),
        falhas[..falhas.len().min(20)].join("\n")
    );
}

/// Percorre a árvore com uma pilha, sem recursão, e devolve o texto reconstruído, o número de nós
/// e onde começa cada `ErrorNode`.
fn percorrer(tree: &Tree, texto: &str) -> (String, usize, Vec<usize>) {
    let mut saida = String::with_capacity(texto.len());
    let mut nos = 0;
    let mut nos_de_erro = Vec::new();
    // Os elementos de cada nó entram na pilha de trás para frente, para sair na ordem do texto.
    let mut pilha = vec![Element::Node(tree.root())];
    while let Some(elemento) = pilha.pop() {
        match elemento {
            Element::Token(i) => saida.push_str(tree.tokens().text(i, texto)),
            Element::Node(no) => {
                nos += 1;
                if tree.kind(no) == SyntaxKind::ErrorNode {
                    nos_de_erro.push(tree.text_range(no).start().into());
                }
                let filhos: Vec<_> = tree.elements(no).collect();
                pilha.extend(filhos.into_iter().rev());
            }
        }
    }
    (saida, nos, nos_de_erro)
}

/// Formata o recuo e o espaço dentro das linhas de todas as regras de `SENIOR_CORPUS`, com 2 e
/// com 4 espaços de recuo. Formatar de
/// novo não pode mudar nada, e o formatador recusa sozinho o resultado que mudaria algum token.
/// Mostra quantas linhas cada estilo mudaria e as regras recusadas, que têm erro de sintaxe.
#[test]
#[ignore = "precisa de SENIOR_CORPUS apontando para uma pasta com regras"]
fn indentacao_das_regras_do_corpus() {
    let raiz =
        std::env::var_os("SENIOR_CORPUS").expect("defina SENIOR_CORPUS com o caminho das regras");
    let arquivos = support::regras(Path::new(&raiz));
    for tab_size in [2, 4] {
        let indent = senior_lsp::format::Indent {
            tab_size,
            spaces: true,
        };
        let (mut linhas, mut mudadas, mut recusadas, mut instaveis) =
            (0, 0, Vec::new(), Vec::new());
        for caminho in &arquivos {
            let Some(texto) = senior_lsp::cp1252::decode(&fs::read(caminho).unwrap()) else {
                continue;
            };
            let tree = senior_lsp::parse(&texto).unwrap();
            linhas += texto.lines().count();
            let Some(edits) = senior_lsp::format::format(&texto, &tree, indent, None) else {
                recusadas.push(caminho.display().to_string());
                continue;
            };
            let linhas_com_troca: std::collections::BTreeSet<usize> = edits
                .iter()
                .map(|e| texto[..usize::from(e.range.start())].matches('\n').count())
                .collect();
            mudadas += linhas_com_troca.len();
            let mut novo = texto.clone();
            for edit in edits.iter().rev() {
                let range = usize::from(edit.range.start())..usize::from(edit.range.end());
                novo.replace_range(range, &edit.new_text);
            }
            let tree = senior_lsp::parse(&novo).unwrap();
            let de_novo = senior_lsp::format::format(&novo, &tree, indent, None);
            if de_novo.as_ref().is_none_or(|e| !e.is_empty()) {
                instaveis.push(caminho.display().to_string());
            }
        }
        eprintln!(
            "{tab_size} espaços: {mudadas} de {linhas} linhas mudariam em {} regras, {} recusadas",
            arquivos.len(),
            recusadas.len()
        );
        for r in recusadas.iter().take(5) {
            eprintln!("  recusada {r}");
        }
        assert!(
            instaveis.is_empty(),
            "formatar de novo mudou: {instaveis:?}"
        );
    }
}

#[test]
#[ignore = "precisa de SENIOR_CORPUS apontando para uma exportação do ERP"]
fn diagnosticos_do_corpus() {
    let raiz =
        std::env::var("SENIOR_CORPUS").expect("defina SENIOR_CORPUS com o caminho da exportação");
    // O erro pelo modo, caminho, posição e código, com a mensagem para mostrar.
    let mut erros = std::collections::BTreeMap::new();
    let mut modos = vec![(SEM_DICIONARIO, None)];
    if let Ok(tbs) = std::env::var("SENIOR_TBS") {
        modos.push((DICIONARIO, Some(tbs)));
    }
    let esperados: BTreeSet<String> = match std::env::var_os("SENIOR_CORPUS_ESPERADOS") {
        Some(arquivo) => fs::read_to_string(arquivo)
            .unwrap()
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .map(str::to_owned)
            .collect(),
        None => BTreeSet::new(),
    };
    for linha in &esperados {
        let modo = linha.split(' ').next().unwrap_or_default();
        assert!(
            [SEM_DICIONARIO, DICIONARIO].contains(&modo),
            "linha da lista sem o modo {SEM_DICIONARIO} ou {DICIONARIO}: {linha}"
        );
        assert!(
            modos.iter().any(|(m, _)| *m == modo),
            "a lista tem erros do modo {modo}, que só roda com SENIOR_TBS: {linha}"
        );
    }
    for (modo, tbs) in &modos {
        let (arquivos, achados) = analisar_pasta(Path::new(&raiz), tbs.as_deref());
        eprintln!(
            "{modo}: {arquivos} arquivos com diagnóstico, {} erros",
            achados.len()
        );
        erros.extend(achados.into_iter().map(|(e, m)| (format!("{modo} {e}"), m)));
    }
    let novos: Vec<_> = erros
        .iter()
        .filter(|(e, _)| !esperados.contains(*e))
        .map(|(e, m)| format!("{e} {m}"))
        .collect();
    let sumidos: Vec<_> = esperados
        .iter()
        .filter(|e| !erros.contains_key(*e))
        .collect();
    assert!(
        novos.is_empty() && sumidos.is_empty(),
        "{} erros fora da lista, os primeiros:\n{}\n{} da lista não apareceram, os primeiros:\n{}",
        novos.len(),
        novos[..novos.len().min(30)].join("\n"),
        sumidos.len(),
        sumidos
            .iter()
            .take(30)
            .map(|e| e.as_str())
            .collect::<Vec<_>>()
            .join("\n"),
    );
}

const SEM_DICIONARIO: &str = "sem-dicionario";
const DICIONARIO: &str = "dicionario";

/// Inicia o servidor na pasta com `analisar_pasta` e junta os diagnósticos de erro publicados,
/// como `caminho:linha:coluna código` e a mensagem, com o caminho relativo à pasta e linha e coluna
/// a partir de 1. Devolve também quantos arquivos receberam diagnósticos. Falha se o dicionário
/// pedido não carregar ou se algum arquivo ficar fora da análise.
fn analisar_pasta(raiz: &Path, tbs: Option<&str>) -> (usize, Vec<(String, String)>) {
    // O stderr vai para um arquivo, que não enche como um pipe que ninguém lê durante a análise.
    let log = std::env::temp_dir().join(format!("senior-lsp-corpus-{}.log", std::process::id()));
    let mut child = Command::new(env!("CARGO_BIN_EXE_senior-lsp"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(fs::File::create(&log).unwrap())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let raiz = raiz.canonicalize().unwrap();
    let uri = senior_lsp::form::uri_from_path(&raiz);
    let mut opcoes = serde_json::json!({ "analisar_pasta": true });
    if let Some(tbs) = tbs {
        opcoes["tbs_producao"] = tbs.into();
    }
    enviar(
        &mut stdin,
        serde_json::json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "capabilities": {}, "initializationOptions": opcoes,
            "workspaceFolders": [{ "uri": uri, "name": "corpus" }] } }),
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
    let (mut arquivos, mut erros, mut fora) = (BTreeSet::new(), Vec::new(), Vec::new());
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
            .to_string();
        arquivos.insert(relativo.clone());
        for d in params["diagnostics"].as_array().unwrap() {
            if d["severity"] != 1 {
                continue;
            }
            let inicio = &d["range"]["start"];
            let chave = format!(
                "{relativo}:{}:{} {}",
                inicio["line"].as_u64().unwrap() + 1,
                inicio["character"].as_u64().unwrap() + 1,
                d["code"].as_str().unwrap_or("-"),
            );
            erros.push((chave, d["message"].as_str().unwrap_or("").to_owned()));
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
        let carregado = format!("senior-lsp: dicionário {tbs} com ");
        assert!(
            stderr.lines().any(|l| l.starts_with(&carregado)),
            "o dicionário {tbs} não carregou:\n{stderr}"
        );
    }
    (arquivos.len(), erros)
}

fn enviar(stdin: &mut impl Write, mensagem: serde_json::Value) {
    let corpo = mensagem.to_string();
    write!(stdin, "Content-Length: {}\r\n\r\n{corpo}", corpo.len()).unwrap();
    stdin.flush().unwrap();
}

fn receber(stdout: &mut impl BufRead) -> serde_json::Value {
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
