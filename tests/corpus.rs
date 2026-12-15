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
//! carrega ou quando um arquivo fica fora da análise por erro interno, que sumiriam com os erros,
//! e quando o `senior-lsp check` não dá exatamente os diagnósticos que o servidor publica.

use std::collections::BTreeSet;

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
        let tbs = tbs.as_deref().map(Path::new);
        let (arquivos, todos) = support::diagnosticos_pelo_lsp(Path::new(&raiz), tbs);
        let achados: Vec<_> = todos.iter().filter(|d| d.nivel == "erro").collect();
        eprintln!(
            "{modo}: {arquivos} arquivos com diagnóstico, {} erros",
            achados.len()
        );
        // O `senior-lsp check` dá os mesmos diagnósticos que o servidor publica, de todos os níveis.
        let (codigo, pelo_check) = support::diagnosticos_pelo_check(Path::new(&raiz), tbs);
        let so_lsp: Vec<_> = todos.iter().filter(|d| !pelo_check.contains(d)).collect();
        let so_check: Vec<_> = pelo_check.iter().filter(|d| !todos.contains(d)).collect();
        assert!(
            so_lsp.is_empty() && so_check.is_empty(),
            "{modo}: o check difere do servidor\nsó no servidor: {:?}\nsó no check: {:?}",
            &so_lsp[..so_lsp.len().min(10)],
            &so_check[..so_check.len().min(10)],
        );
        assert_eq!(codigo, i32::from(!achados.is_empty()), "{modo}");
        erros.extend(
            achados
                .into_iter()
                .map(|d| (format!("{modo} {}", d.chave()), d.mensagem.clone())),
        );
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
