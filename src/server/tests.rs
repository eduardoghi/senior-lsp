//! Conversa com o servidor por uma conexão em memória, como um editor faria.

use std::thread::JoinHandle;
use std::time::Duration;

use lsp_server::{Connection, ErrorCode, Message, Notification, Request, RequestId, Response};
use lsp_types::notification::{
    DidChangeConfiguration, DidChangeTextDocument, DidCloseTextDocument, DidOpenTextDocument, Exit,
    Initialized, Notification as _, PublishDiagnostics, ShowMessage,
};
use lsp_types::request::{
    Completion, DocumentSymbolRequest, GotoDefinition, HoverRequest, Initialize,
    PrepareRenameRequest, References, Rename, Request as _, Shutdown,
};
use lsp_types::{
    ClientCapabilities, GeneralClientCapabilities, InitializeResult, PositionEncodingKind,
    PublishDiagnosticsParams, Uri,
};
use serde_json::json;

struct Editor {
    conn: Connection,
    server: Option<JoinHandle<super::Result<()>>>,
    next_id: i32,
    /// Capacidades que o servidor anunciou no `initialize`.
    capabilities: serde_json::Value,
    /// Notificações que chegaram enquanto o editor esperava a resposta de um pedido, como os
    /// diagnósticos que o comando de troca de tipo publica antes de responder.
    pending: std::cell::RefCell<std::collections::VecDeque<Message>>,
}

impl Editor {
    /// Sobe o servidor e faz o `initialize`. Devolve o editor e a codificação que o servidor
    /// escolheu.
    fn start(encodings: Option<Vec<PositionEncodingKind>>) -> (Editor, PositionEncodingKind) {
        Editor::start_with(encodings, json!(null))
    }

    /// Como o `start`, com as opções de inicialização do editor.
    fn start_with(
        encodings: Option<Vec<PositionEncodingKind>>,
        options: serde_json::Value,
    ) -> (Editor, PositionEncodingKind) {
        let (client, server_conn) = Connection::memory();
        let server = std::thread::spawn(move || super::run(server_conn));
        let mut editor = Editor {
            conn: client,
            server: Some(server),
            next_id: 0,
            capabilities: json!(null),
            pending: Default::default(),
        };
        let capabilities = ClientCapabilities {
            general: Some(GeneralClientCapabilities {
                position_encodings: encodings,
                ..GeneralClientCapabilities::default()
            }),
            ..ClientCapabilities::default()
        };
        let mut params = json!({ "capabilities": capabilities, "initializationOptions": options });
        // `snippetSupport` dentro das opções vira capacidade do editor, para os testes dos modelos.
        if let Some(snippets) = params["initializationOptions"]
            .as_object_mut()
            .and_then(|o| o.remove("snippetSupport"))
        {
            params["capabilities"]["textDocument"] =
                json!({ "completion": { "completionItem": { "snippetSupport": snippets } } });
        }
        // `resolveDetail` dentro das opções vira o `resolveSupport` do completar.
        if let Some(true) = params["initializationOptions"]
            .as_object_mut()
            .and_then(|o| o.remove("resolveDetail"))
            .and_then(|v| v.as_bool())
        {
            params["capabilities"]["textDocument"] = json!({ "completion": { "completionItem": {
                "resolveSupport": { "properties": ["detail"] } } } });
        }
        // `workDoneProgress` dentro das opções vira capacidade do editor, para o teste do progresso
        // da análise da pasta.
        if let Some(progress) = params["initializationOptions"]
            .as_object_mut()
            .and_then(|o| o.remove("workDoneProgress"))
        {
            params["capabilities"]["window"] = json!({ "workDoneProgress": progress });
        }
        // `workspaceFolders` dentro das opções vira parâmetro do initialize, para os testes da
        // análise da pasta.
        if let Some(folders) = params["initializationOptions"]
            .as_object_mut()
            .and_then(|o| o.remove("workspaceFolders"))
        {
            params["workspaceFolders"] = folders;
        }
        let response = editor.request(Initialize::METHOD, params);
        let result = response.response_result.unwrap();
        editor.capabilities = result["capabilities"].clone();
        let result: InitializeResult = serde_json::from_value(result).unwrap();
        editor.notify(Initialized::METHOD, json!({}));
        (editor, result.capabilities.position_encoding.unwrap())
    }

    fn request(&mut self, method: &str, params: serde_json::Value) -> Response {
        self.next_id += 1;
        let id = RequestId::from(self.next_id);
        let request = Request::new(id.clone(), method.to_owned(), params);
        self.conn.sender.send(request.into()).unwrap();
        // Lê direto da conexão, porque o `recv` devolveria de novo as notificações guardadas.
        loop {
            let message = self
                .conn
                .receiver
                .recv_timeout(Duration::from_secs(5))
                .expect("o servidor não respondeu");
            match message {
                Message::Response(r) if r.id == id => return r,
                Message::Notification(n) => self.pending.borrow_mut().push_back(n.into()),
                _ => continue,
            }
        }
    }

    fn notify(&self, method: &str, params: serde_json::Value) {
        let n = Notification::new(method.to_owned(), params);
        self.conn.sender.send(n.into()).unwrap();
    }

    fn recv(&self) -> Message {
        if let Some(message) = self.pending.borrow_mut().pop_front() {
            return message;
        }
        self.conn
            .receiver
            .recv_timeout(Duration::from_secs(5))
            .expect("o servidor não respondeu")
    }

    /// Próxima publicação de diagnósticos.
    fn diagnostics(&self) -> PublishDiagnosticsParams {
        loop {
            match self.recv() {
                Message::Notification(n) if n.method == PublishDiagnostics::METHOD => {
                    return serde_json::from_value(n.params).unwrap();
                }
                _ => continue,
            }
        }
    }

    /// Próximo aviso `window/showMessage` do servidor.
    fn warning(&self) -> String {
        loop {
            match self.recv() {
                Message::Notification(n) if n.method == ShowMessage::METHOD => {
                    return n.params["message"].as_str().unwrap().to_owned();
                }
                _ => continue,
            }
        }
    }

    fn open(&self, uri: &str, version: i32, text: &str) {
        self.open_as(uri, "lsp-senior", version, text);
    }

    fn open_as(&self, uri: &str, language: &str, version: i32, text: &str) {
        self.notify(
            DidOpenTextDocument::METHOD,
            json!({ "textDocument": {
                "uri": uri, "languageId": language, "version": version, "text": text } }),
        );
    }

    fn change(&self, uri: &str, version: i32, text: &str) {
        self.notify(
            DidChangeTextDocument::METHOD,
            json!({ "textDocument": { "uri": uri, "version": version },
                    "contentChanges": [{ "text": text }] }),
        );
    }

    /// Mudanças incrementais, cada uma como `(linha inicial, coluna inicial, linha final, coluna
    /// final, texto)`.
    fn change_ranges(&self, uri: &str, version: i32, edits: &[(u32, u32, u32, u32, &str)]) {
        let changes: Vec<_> = edits
            .iter()
            .map(|&(l1, c1, l2, c2, text)| {
                json!({ "range": { "start": { "line": l1, "character": c1 },
                                   "end": { "line": l2, "character": c2 } }, "text": text })
            })
            .collect();
        self.notify(
            DidChangeTextDocument::METHOD,
            json!({ "textDocument": { "uri": uri, "version": version },
                    "contentChanges": changes }),
        );
    }

    fn close(&self, uri: &str) {
        self.notify(
            DidCloseTextDocument::METHOD,
            json!({ "textDocument": { "uri": uri } }),
        );
    }

    /// `shutdown` e `exit`, e espera o servidor terminar sem erro.
    fn stop(mut self) {
        let response = self.request(Shutdown::METHOD, json!(null));
        assert!(response.response_result.is_ok());
        self.notify(Exit::METHOD, json!(null));
        self.server.take().unwrap().join().unwrap().unwrap();
    }

    /// Confere que nenhuma mensagem chegou, para os casos em que o servidor deve ficar quieto.
    fn quiet(&self) {
        assert!(
            self.conn
                .receiver
                .recv_timeout(Duration::from_millis(200))
                .is_err(),
            "o servidor mandou uma mensagem"
        );
    }
}

const RULE: &str = "file:///regras/EXEMPLO.LSP/Rule.txt";

/// Pedido e notificação que só existem nos testes e dão pânico no servidor.
pub(super) const PANIC: &str = "senior-lsp/panicoDeTeste";

fn uri(s: &str) -> Uri {
    s.parse().unwrap()
}

#[test]
fn sem_codificacao_oferecida_usa_utf16() {
    let (editor, encoding) = Editor::start(None);
    assert_eq!(encoding, PositionEncodingKind::UTF16);
    editor.stop();
}

#[test]
fn com_utf8_oferecido_usa_utf8() {
    let offered = vec![PositionEncodingKind::UTF16, PositionEncodingKind::UTF8];
    let (editor, encoding) = Editor::start(Some(offered));
    assert_eq!(encoding, PositionEncodingKind::UTF8);
    editor.stop();
}

#[test]
fn avisa_das_opcoes_fora_do_formato() {
    let (editor, _) = Editor::start_with(
        None,
        json!({
            "tbs_producao": 5,
            "tbs_teste": null,
            "analisar_pasta": "sim",
            "tipo_padrao": "identificador",
            "tbs_produção": "/tmp/sapiens.tbs"
        }),
    );
    let mut avisos = Vec::new();
    while avisos.len() < 4 {
        if let Message::Notification(n) = editor.recv()
            && n.method == lsp_types::notification::LogMessage::METHOD
        {
            avisos.push(n.params["message"].as_str().unwrap().to_owned());
        }
    }
    avisos.sort();
    assert_eq!(
        avisos,
        [
            "senior-lsp: a opção analisar_pasta = \"sim\" deveria ser true ou false.",
            "senior-lsp: a opção tbs_producao = 5 deveria ser texto.",
            "senior-lsp: a opção tbs_produção = \"/tmp/sapiens.tbs\" não é uma opção do senior-lsp.",
            "senior-lsp: a opção tipo_padrao = \"identificador\" não é comum, tela nem relatorio, e vale regra comum.",
        ]
    );
    editor.stop();
}

#[test]
fn capacidades_incompletas_nao_derrubam_o_initialize() {
    // O `semanticTokens` sem `tokenTypes` e o `positionEncodings` com valores que não são texto
    // não passam por `InitializeParams`, mas o servidor só precisa do resto.
    let (client, server_conn) = Connection::memory();
    let server = std::thread::spawn(move || super::run(server_conn));
    let request = Request::new(
        RequestId::from(1),
        Initialize::METHOD.to_owned(),
        json!({
            "capabilities": {
                "textDocument": { "semanticTokens": { "requests": { "full": true } } },
                "general": { "positionEncodings": [1, "utf-16", "utf-8"] },
                "workspace": 7
            },
            "workspaceFolders": "isto não é uma lista",
            "rootUri": 3
        }),
    );
    client.sender.send(request.into()).unwrap();
    let Message::Response(response) = client
        .receiver
        .recv_timeout(Duration::from_secs(5))
        .unwrap()
    else {
        panic!("esperava a resposta do initialize");
    };
    let result: InitializeResult =
        serde_json::from_value(response.response_result.unwrap()).unwrap();
    assert_eq!(
        result.capabilities.position_encoding,
        Some(PositionEncodingKind::UTF8)
    );
    let notify = |method: &str, params| {
        let n = Notification::new(method.to_owned(), params);
        client.sender.send(n.into()).unwrap();
    };
    notify(Initialized::METHOD, json!({}));
    let shutdown = Request::new(RequestId::from(2), Shutdown::METHOD.to_owned(), json!(null));
    client.sender.send(shutdown.into()).unwrap();
    let Message::Response(_) = client
        .receiver
        .recv_timeout(Duration::from_secs(5))
        .unwrap()
    else {
        panic!("esperava a resposta do shutdown");
    };
    notify(Exit::METHOD, json!(null));
    server.join().unwrap().unwrap();
}

#[test]
fn abrir_corrigir_e_fechar() {
    let (editor, _) = Editor::start(None);

    editor.open(RULE, 1, "x = 1;\ny = #;");
    let d = editor.diagnostics();
    assert_eq!(d.uri, uri(RULE));
    assert_eq!(d.version, Some(1));
    assert_eq!(d.diagnostics.len(), 2);
    assert_eq!(d.diagnostics[0].range.start.line, 1);

    editor.change(RULE, 2, "x = 1;\ny = 2;");
    let d = editor.diagnostics();
    assert_eq!(d.version, Some(2));
    assert!(d.diagnostics.is_empty());

    editor.change(RULE, 3, "x = 1");
    assert_eq!(editor.diagnostics().diagnostics.len(), 1);

    // Fechar limpa os erros que estavam no editor.
    editor.close(RULE);
    let d = editor.diagnostics();
    assert!(d.diagnostics.is_empty());
    assert_eq!(d.version, None);
    editor.stop();
}

#[test]
fn sincronizacao_incremental() {
    let (editor, _) = Editor::start(None);
    assert_eq!(editor.capabilities["textDocumentSync"], 2);

    editor.open(RULE, 1, "x = 1;\r\ny = \"ç😀\";\r\nz = 3;");
    assert!(editor.diagnostics().diagnostics.is_empty());

    // Apaga o `;` da primeira linha, que termina em CRLF. O erro aparece no lugar do `;`.
    editor.change_ranges(RULE, 2, &[(0, 5, 0, 6, "")]);
    let d = editor.diagnostics();
    assert_eq!(d.version, Some(2));
    assert_eq!(d.diagnostics.len(), 1);
    assert_eq!(d.diagnostics[0].range.start.line, 0);

    // Várias mudanças numa notificação, a segunda sobre o texto que a primeira deixou. A coluna
    // depois do emoji conta duas unidades de UTF-16 para ele.
    editor.change_ranges(
        RULE,
        3,
        &[(0, 5, 0, 5, ";"), (1, 5, 1, 7, ""), (1, 5, 1, 5, "😀")],
    );
    let d = editor.diagnostics();
    assert_eq!(d.version, Some(3));
    assert!(d.diagnostics.is_empty());

    // Troca no fim do arquivo, depois da última quebra, e uma mudança com o texto inteiro.
    editor.change_ranges(RULE, 4, &[(2, 6, 2, 6, "\r\nw = #;")]);
    let d = editor.diagnostics();
    assert_eq!(d.diagnostics.len(), 2);
    assert_eq!(d.diagnostics[0].range.start.line, 3);
    editor.change(RULE, 5, "x = 1;");
    assert!(editor.diagnostics().diagnostics.is_empty());
    editor.change_ranges(RULE, 6, &[(0, 6, 0, 6, " y")]);
    assert_eq!(editor.diagnostics().diagnostics.len(), 1);
    editor.stop();
}

#[test]
fn sincronizacao_incremental_em_utf8() {
    let (editor, _) = Editor::start(Some(vec![PositionEncodingKind::UTF8]));
    editor.open(RULE, 1, "x = \"é😀\";\ny = 1;");
    assert!(editor.diagnostics().diagnostics.is_empty());
    // Em UTF-8 a coluna conta bytes, e o `;` fica na coluna 12.
    editor.change_ranges(RULE, 2, &[(0, 12, 0, 13, "")]);
    let d = editor.diagnostics();
    assert_eq!(d.diagnostics.len(), 1);
    assert_eq!(d.diagnostics[0].range.start.line, 0);
    editor.stop();
}

#[test]
fn colunas_em_utf16_e_utf8() {
    let text = "x = \"ção😀\"";
    let (editor, _) = Editor::start(None);
    editor.open(RULE, 1, text);
    assert_eq!(
        editor.diagnostics().diagnostics[0].range.start.character,
        11
    );
    editor.stop();

    let (editor, _) = Editor::start(Some(vec![PositionEncodingKind::UTF8]));
    editor.open(RULE, 1, text);
    assert_eq!(
        editor.diagnostics().diagnostics[0].range.start.character,
        15
    );
    editor.stop();
}

#[test]
fn so_analisa_rule_txt() {
    let (editor, _) = Editor::start(None);
    editor.open_as(
        "file:///docs/README.txt",
        "plaintext",
        1,
        "isto não é regra #",
    );
    editor.change("file:///docs/README.txt", 2, "outra coisa #");
    editor.close("file:///docs/README.txt");
    editor.quiet();
    editor.open("file:///x/rule.TXT", 1, "#");
    assert_eq!(editor.diagnostics().diagnostics.len(), 2);
    editor.stop();
}

#[test]
fn pedido_desconhecido_nao_derruba_o_servidor() {
    let (mut editor, _) = Editor::start(None);
    let params =
        json!({ "textDocument": { "uri": RULE }, "position": { "line": 0, "character": 0 } });
    let response = editor.request("textDocument/typeDefinition", params);
    assert_eq!(
        response.response_result.unwrap_err().code,
        ErrorCode::MethodNotFound as i32
    );
    // O servidor continua atendendo depois.
    editor.open(RULE, 1, "x = 1;");
    assert!(editor.diagnostics().diagnostics.is_empty());
    editor.stop();
}

#[test]
fn pedido_fora_do_formato_vira_erro_e_o_servidor_segue() {
    let (mut editor, _) = Editor::start(None);
    editor.open(RULE, 1, "x = 1;");
    assert!(editor.diagnostics().diagnostics.is_empty());

    let malformados = [
        (
            HoverRequest::METHOD,
            json!({ "textDocument": { "uri": RULE } }),
        ),
        (HoverRequest::METHOD, json!(null)),
        (Rename::METHOD, json!([1, 2])),
        ("senior-lsp/tipoRegra", json!({})),
        ("senior-lsp/tipoRegra", json!("x")),
    ];
    for (method, params) in malformados {
        let error = editor.request(method, params).response_result.unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidParams as i32, "{method}");
        assert!(
            error.message.starts_with("parâmetros inválidos"),
            "{method}"
        );
    }

    // Notificação não tem resposta, então a que vem fora do formato é só ignorada.
    editor.notify(
        DidChangeTextDocument::METHOD,
        json!({ "textDocument": { "uri": RULE }, "contentChanges": [] }),
    );
    editor.notify(DidOpenTextDocument::METHOD, json!(null));
    editor.notify(DidCloseTextDocument::METHOD, json!({ "textDocument": 5 }));
    editor.quiet();

    editor.change(RULE, 2, "x = ;");
    assert!(!editor.diagnostics().diagnostics.is_empty());
    editor.stop();
}

#[test]
fn panico_vira_erro_interno_e_o_servidor_segue() {
    let (mut editor, _) = Editor::start(None);
    editor.open(RULE, 1, "x = 1;");
    assert!(editor.diagnostics().diagnostics.is_empty());

    let error = editor
        .request(PANIC, json!(null))
        .response_result
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::InternalError as i32);
    assert_eq!(error.message, "erro interno do senior-lsp: pânico de teste");
    editor.notify(PANIC, json!(null));

    // O documento aberto antes continua valendo.
    let hover = editor.request(
        HoverRequest::METHOD,
        json!({ "textDocument": { "uri": RULE }, "position": { "line": 0, "character": 0 } }),
    );
    assert!(hover.response_result.is_ok());
    editor.change(RULE, 2, "x = ;");
    assert!(!editor.diagnostics().diagnostics.is_empty());
    editor.stop();
}

#[test]
fn definicao_referencias_hover_e_simbolos() {
    let text = "definir numero nTotal;\n\
                definir funcao Soma(numero p);\n\
                nTotal = 0;\n\
                Soma(2);\n\
                funcao Soma(numero p); {\n\
                \x20 definir alfa aLocal;\n\
                \x20 ntotal = nTotal + p;\n\
                }";
    let (mut editor, _) = Editor::start(None);
    editor.open(RULE, 1, text);
    editor.diagnostics();
    let at = |line: u32, character: u32| json!({ "textDocument": { "uri": RULE }, "position": { "line": line, "character": character } });
    let lines = |v: &serde_json::Value| -> Vec<u64> {
        v.as_array()
            .unwrap()
            .iter()
            .map(|l| l["range"]["start"]["line"].as_u64().unwrap())
            .collect()
    };

    // `ntotal`, em minúsculas na linha 6, vai para o `definir` da linha 0.
    let r = editor.request(GotoDefinition::METHOD, at(6, 3));
    assert_eq!(lines(&r.response_result.unwrap()), [0]);

    let mut params = at(0, 16);
    params["context"] = json!({ "includeDeclaration": true });
    let r = editor.request(References::METHOD, params);
    assert_eq!(lines(&r.response_result.unwrap()), [0, 2, 6, 6]);

    // A chamada alcança o `definir funcao` e a `funcao`.
    let r = editor.request(GotoDefinition::METHOD, at(3, 1));
    assert_eq!(lines(&r.response_result.unwrap()), [1, 4]);

    let r = editor.request(HoverRequest::METHOD, at(6, 20));
    let hover = r.response_result.unwrap();
    let value = hover["contents"]["value"].as_str().unwrap();
    assert!(value.contains("funcao Soma(numero p);"), "{value}");
    assert!(
        value.ends_with("Parâmetro definido na linha 2, também na linha 5"),
        "{value}"
    );

    // Função do ERP mostra a declaração que o compilador usa.
    editor.change(RULE, 2, "definir alfa a;\nIntParaAlfa(1, a);");
    editor.diagnostics();
    let r = editor.request(HoverRequest::METHOD, at(1, 3));
    let hover = r.response_result.unwrap();
    let value = hover["contents"]["value"].as_str().unwrap();
    assert!(
        value.contains("Funcao IntParaAlfa(Numero Origem, Alfa end Retorno);"),
        "{value}"
    );
    // E o link da página dela na documentação da Senior.
    assert!(
        value.ends_with(
            "([documentação da Senior](https://documentacao.senior.com.br/tecnologia/5.10.4/lsp/funcoes/gerais/intparaalfa.htm))"
        ),
        "{value}"
    );
    editor.change(RULE, 3, text);
    editor.diagnostics();

    // Hover fora de nome é `null`.
    let r = editor.request(HoverRequest::METHOD, at(2, 7));
    assert!(r.response_result.unwrap().is_null());

    let r = editor.request(
        DocumentSymbolRequest::METHOD,
        json!({ "textDocument": { "uri": RULE } }),
    );
    let symbols = r.response_result.unwrap();
    let names: Vec<_> = symbols
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["nTotal", "Soma"]);
    assert_eq!(symbols[0]["detail"], "numero");
    assert_eq!(symbols[1]["children"][0]["name"], "aLocal");
    assert_eq!(symbols[1]["children"][0]["detail"], "alfa");
    editor.stop();
}

#[test]
fn variavel_dentro_do_sql_vai_para_o_definir() {
    let text = "definir numero nCodEmp;\n\
                definir funcao Busca(numero pCod);\n\
                ExecSql \"UPDATE T SET A = 1 WHERE B = :ncodemp \\\n\
                \x20 AND C = :pCod\";\n\
                funcao Busca(numero pCod); {\n\
                \x20 ExecSql \"UPDATE T SET A = :pcod WHERE B = :nCodEmp AND C = :nNada\";\n\
                }";
    let (mut editor, _) = Editor::start(None);
    editor.open(RULE, 1, text);
    editor.diagnostics();
    let at = |line: u32, character: u32| json!({ "textDocument": { "uri": RULE }, "position": { "line": line, "character": character } });
    let lines = |v: &serde_json::Value| -> Vec<u64> {
        v.as_array()
            .unwrap()
            .iter()
            .map(|l| l["range"]["start"]["line"].as_u64().unwrap())
            .collect()
    };

    // O parâmetro vale dentro da própria função e a variável em qualquer lugar.
    let r = editor.request(GotoDefinition::METHOD, at(5, 29));
    assert_eq!(lines(&r.response_result.unwrap()), [1, 4]);
    let r = editor.request(GotoDefinition::METHOD, at(5, 50));
    assert_eq!(lines(&r.response_result.unwrap()), [0]);
    let r = editor.request(GotoDefinition::METHOD, at(2, 41));
    assert_eq!(lines(&r.response_result.unwrap()), [0]);
    // Nome sem `definir`, e o parâmetro de uma função vista de fora dela, não levam a lugar nenhum.
    let r = editor.request(GotoDefinition::METHOD, at(5, 64));
    assert!(lines(&r.response_result.unwrap()).is_empty());
    let r = editor.request(GotoDefinition::METHOD, at(3, 13));
    assert!(lines(&r.response_result.unwrap()).is_empty());

    let r = editor.request(HoverRequest::METHOD, at(2, 41));
    let hover = r.response_result.unwrap();
    let value = hover["contents"]["value"].as_str().unwrap();
    assert!(value.contains("definir numero nCodEmp;"), "{value}");
    assert!(value.ends_with("Variável definida na linha 1"), "{value}");
    // O hover cobre só o nome, sem os dois pontos.
    assert_eq!(hover["range"]["start"]["character"], 39);
    assert_eq!(hover["range"]["end"]["character"], 46);
    let r = editor.request(HoverRequest::METHOD, at(5, 64));
    assert!(r.response_result.unwrap().is_null());
    editor.stop();
}

#[test]
fn coluna_do_cursor_vai_para_o_select() {
    let text = "definir cursor cur;\n\
                cur.SQL \"SELECT E070EMP.CodEmp, \\\n\
                \x20 NOMEMP AS nome, COUNT(*) \\\n\
                \x20 FROM E070EMP\";\n\
                cur.AbrirCursor();\n\
                x = cur.codemp;\n\
                y = cur.Nome;\n\
                z = cur.Inexistente;";
    let (mut editor, _) = Editor::start(None);
    editor.open(RULE, 1, text);
    editor.diagnostics();
    let at = |line: u32, character: u32| json!({ "textDocument": { "uri": RULE }, "position": { "line": line, "character": character } });
    let range = |v: &serde_json::Value| {
        let r = &v.as_array().unwrap()[0]["range"];
        [
            r["start"]["line"].as_u64().unwrap(),
            r["start"]["character"].as_u64().unwrap(),
            r["end"]["character"].as_u64().unwrap(),
        ]
    };

    // O campo de `TABELA.CAMPO` e o apelido, e a caixa não importa.
    let r = editor.request(GotoDefinition::METHOD, at(5, 11));
    assert_eq!(range(&r.response_result.unwrap()), [1, 24, 30]);
    let r = editor.request(GotoDefinition::METHOD, at(6, 10));
    assert_eq!(range(&r.response_result.unwrap()), [2, 12, 16]);
    // Coluna fora da lista do SELECT não leva a lugar nenhum, e o cursor continua indo para o `definir`.
    let r = editor.request(GotoDefinition::METHOD, at(7, 12));
    assert!(r.response_result.unwrap().as_array().unwrap().is_empty());
    let r = editor.request(GotoDefinition::METHOD, at(5, 5));
    assert_eq!(range(&r.response_result.unwrap())[0], 0);
    editor.stop();
}

#[test]
fn pedido_em_documento_fechado_responde_null() {
    let (mut editor, _) = Editor::start(None);
    let params =
        json!({ "textDocument": { "uri": RULE }, "position": { "line": 0, "character": 0 } });
    let r = editor.request(GotoDefinition::METHOD, params);
    assert!(r.response_result.unwrap().is_null());
    editor.stop();
}

#[test]
fn funcao_de_outra_regra_do_formulario_sgi() {
    let base = std::env::temp_dir().join(format!("senior-lsp-sgi-{}", std::process::id()));
    let form = base.join("Formulários SGI/interface/F1");
    let action = form.join("actions/A1");
    std::fs::create_dir_all(&action).unwrap();
    let root_rule = form.join("rule.txt");
    std::fs::write(
        &root_rule,
        "definir funcao Atualiza(numero p);\nx = 1;\nfuncao Atualiza(numero p); { }",
    )
    .unwrap();
    let action_rule = action.join("rule.txt");
    let uri = crate::form::uri_from_path(&action_rule);

    let (mut editor, _) = Editor::start(None);
    editor.open(&uri, 1, "Atualiza(1);\nAtualiza(\"a\");\nOutra();");
    let codes: Vec<_> = editor
        .diagnostics()
        .diagnostics
        .into_iter()
        .map(|d| d.code.unwrap())
        .collect();
    let code = |c: &str| lsp_types::NumberOrString::String(c.to_owned());
    // Tipo errado na função herdada e nome que não existe em lugar nenhum.
    assert_eq!(codes, [code("SEN047"), code("SEN052")]);

    let at = json!({ "textDocument": { "uri": uri }, "position": { "line": 0, "character": 2 } });
    let r = editor.request(GotoDefinition::METHOD, at.clone());
    let locations = r.response_result.unwrap();
    assert_eq!(
        locations[0]["uri"],
        crate::form::uri_from_path(&root_rule).as_str()
    );
    assert_eq!(locations[0]["range"]["start"]["line"], 2);

    let r = editor.request(HoverRequest::METHOD, at);
    let hover = r.response_result.unwrap();
    let value = hover["contents"]["value"].as_str().unwrap();
    assert!(
        value.contains("definir funcao Atualiza(numero p);"),
        "{value}"
    );
    assert!(value.contains("linha 3"), "{value}");
    editor.stop();
    std::fs::remove_dir_all(&base).unwrap();
}

#[test]
fn variavel_e_referencias_entre_regras_do_formulario_sgi() {
    let base = std::env::temp_dir().join(format!("senior-lsp-sgi-ref-{}", std::process::id()));
    let form = base.join("Formulários SGI/interface/F1");
    for d in ["actions/A1", "actions/A2"] {
        std::fs::create_dir_all(form.join(d)).unwrap();
    }
    let root = form.join("rule.txt");
    std::fs::write(&root, "definir alfa aNome;\naNome = \"x\";").unwrap();
    std::fs::write(form.join("actions/A2/rule.txt"), "aNome = \"y\";").unwrap();
    let a1 = form.join("actions/A1/rule.txt");
    std::fs::write(&a1, "aNome = 1;").unwrap();
    let a1_uri = crate::form::uri_from_path(&a1);
    let root_uri = crate::form::uri_from_path(&root);

    let (mut editor, _) = Editor::start(None);
    // O tipo vem da raiz, então número na variável alfa herdada é erro.
    editor.open(&a1_uri, 1, "aNome = 1;");
    let d = editor.diagnostics();
    assert_eq!(
        d.diagnostics[0].code,
        Some(lsp_types::NumberOrString::String("SEN043".to_owned()))
    );

    let at = |uri: &str, line: u32, character: u32| json!({ "textDocument": { "uri": uri }, "position": { "line": line, "character": character } });
    let r = editor.request(GotoDefinition::METHOD, at(&a1_uri, 0, 2));
    let locations = r.response_result.unwrap();
    assert_eq!(locations[0]["uri"], root_uri.as_str());

    let r = editor.request(HoverRequest::METHOD, at(&a1_uri, 0, 2));
    let hover = r.response_result.unwrap();
    let value = hover["contents"]["value"].as_str().unwrap();
    assert!(value.contains("definir alfa aNome;"), "{value}");
    assert!(value.contains("Variável definida em"), "{value}");

    // Da ação vêm a definição e o uso na raiz e os usos nas duas ações.
    let mut params = at(&a1_uri, 0, 2);
    params["context"] = json!({ "includeDeclaration": true });
    let r = editor.request(References::METHOD, params);
    let refs = r.response_result.unwrap();
    let files: Vec<_> = refs
        .as_array()
        .unwrap()
        .iter()
        .map(|l| {
            l["uri"]
                .as_str()
                .unwrap()
                .rsplit('/')
                .nth(1)
                .unwrap()
                .to_owned()
        })
        .collect();
    assert_eq!(files, ["F1", "F1", "A1", "A2"]);

    // Renomear a partir da ação troca na raiz e nas duas ações.
    let params = json!({ "textDocument": { "uri": a1_uri },
                         "position": { "line": 0, "character": 2 }, "newName": "aCliente" });
    let r = editor.request(Rename::METHOD, params);
    let changes = r.response_result.unwrap()["changes"]
        .as_object()
        .unwrap()
        .clone();
    assert_eq!(changes.len(), 3);
    assert_eq!(changes[root_uri.as_str()].as_array().unwrap().len(), 2);

    // Da raiz vêm os usos nela e nas duas ações.
    editor.open(&root_uri, 1, "definir alfa aNome;\naNome = \"x\";");
    editor.diagnostics();
    let mut params = at(&root_uri, 0, 15);
    params["context"] = json!({ "includeDeclaration": false });
    let r = editor.request(References::METHOD, params);
    assert_eq!(r.response_result.unwrap().as_array().unwrap().len(), 3);
    editor.stop();
    std::fs::remove_dir_all(&base).unwrap();
}

#[test]
fn completar_nomes() {
    let text = "definir numero nTotal;\n\
                definir funcao Soma(numero pValor);\n\
                nT\n\
                funcao Soma(numero pValor); {\n\
                \x20 pV\n\
                }\n\
                @ nT dentro do comentario @\n\
                cur.Ab";
    let (mut editor, _) = Editor::start(None);
    editor.open(RULE, 1, text);
    editor.diagnostics();
    let mut complete = |line: u32, character: u32| -> Vec<std::string::String> {
        let params = json!({ "textDocument": { "uri": RULE },
                             "position": { "line": line, "character": character } });
        let r = editor.request(Completion::METHOD, params);
        r.response_result
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["label"].as_str().unwrap().to_owned())
            .collect()
    };
    // Variável do arquivo, sem diferença de caixa.
    assert_eq!(complete(2, 2), ["nTotal"]);
    // Parâmetro só dentro da função dele.
    assert_eq!(complete(4, 4), ["pValor"]);
    // Funções do ERP e palavras da linguagem.
    let int = complete(2, 0);
    assert!(int.contains(&"IntParaAlfa".to_owned()) && int.contains(&"Enquanto".to_owned()));
    assert!(!int.contains(&"pValor".to_owned()));
    // Nada dentro de comentário nem depois de ponto.
    assert!(complete(6, 4).is_empty());
    assert!(complete(7, 6).is_empty());
    editor.stop();
}

#[test]
fn renomear() {
    let text = "definir numero x;\n\
                definir funcao f(numero x);\n\
                X = 1; Mensagem(Erro, \"x\"); @ x @\n\
                IntParaAlfa(x, a);\n\
                funcao f(numero x); { x = 2; }";
    let (mut editor, _) = Editor::start(None);
    editor.open(RULE, 1, text);
    editor.diagnostics();
    let rename = |editor: &mut Editor, line: u32, character: u32, name: &str| {
        let params = json!({ "textDocument": { "uri": RULE },
                             "position": { "line": line, "character": character },
                             "newName": name });
        editor.request(Rename::METHOD, params)
    };
    // A global `x` muda na definição e nos dois usos, com caixa diferente inclusive. O parâmetro,
    // a string e o comentário ficam.
    let r = rename(&mut editor, 0, 15, "nTotal");
    let edit = r.response_result.unwrap();
    let edits = edit["changes"][RULE].as_array().unwrap();
    let mut places: Vec<_> = edits
        .iter()
        .map(|e| {
            (
                e["range"]["start"]["line"].as_u64().unwrap(),
                e["range"]["start"]["character"].as_u64().unwrap(),
            )
        })
        .collect();
    places.sort();
    assert_eq!(places, [(0, 15), (2, 0), (3, 12)]);
    assert!(edits.iter().all(|e| e["newText"] == "nTotal"));

    // O parâmetro muda só dentro da função dele e no `definir funcao`.
    let r = rename(&mut editor, 4, 23, "p");
    let edit = r.response_result.unwrap();
    assert_eq!(edit["changes"][RULE].as_array().unwrap().len(), 3);

    // Recusas.
    for name in ["1x", "se", "f"] {
        let r = rename(&mut editor, 0, 15, name);
        assert!(r.response_result.is_err(), "{name}");
    }
    // Função do ERP não se renomeia.
    let params =
        json!({ "textDocument": { "uri": RULE }, "position": { "line": 3, "character": 2 } });
    let r = editor.request(PrepareRenameRequest::METHOD, params);
    assert!(r.response_result.unwrap().is_null());
    editor.stop();
}

#[test]
fn regras_de_modelo_de_relatorio() {
    let base = std::env::temp_dir().join(format!("senior-lsp-modelo-{}", std::process::id()));
    let model = base.join("Modelos/M1.GER");
    std::fs::create_dir_all(&model).unwrap();
    let functions = r#"{ "function_rule": { "rule": { "prop_name": "SFunctionRule", "lines": [
  "Definir Funcao Soma(Numero p);",
  "Funcao Soma(Numero p); { }"
] } } }"#;
    std::fs::write(model.join("Base_Structure.json"), functions).unwrap();
    let header = r#"{ "children": [ { "rule": { "prop_name": "SOnPrint", "lines": [
  "Definir Alfa aTxt;",
  "Soma(\"x\");",
  "AlteraControle(\"Campo\", \"Descrição\", \"Folha\");",
  "Inexistente(1);"
] } } ] }"#;
    let header_path = model.join("Cabecalho.json");
    std::fs::write(&header_path, header).unwrap();
    let uri = crate::form::uri_from_path(&header_path);

    let (mut editor, _) = Editor::start(None);
    editor.open(&uri, 1, header);
    let d = editor.diagnostics();
    let found: Vec<_> = d
        .diagnostics
        .iter()
        .map(|d| {
            let lsp_types::NumberOrString::String(code) = d.code.clone().unwrap() else {
                unreachable!()
            };
            (code, d.range.start.line, d.range.start.character)
        })
        .collect();
    // O tipo errado na função do modelo e o nome desconhecido, nas linhas do JSON. A função de
    // relatório `AlteraControle` não dá erro.
    assert_eq!(
        found,
        [("SEN047".to_owned(), 2, 8), ("SEN052".to_owned(), 4, 3)]
    );

    let at = |line: u32, character: u32| json!({ "textDocument": { "uri": uri }, "position": { "line": line, "character": character } });
    let r = editor.request(HoverRequest::METHOD, at(3, 5));
    let hover = r.response_result.unwrap();
    assert!(
        hover["contents"]["value"]
            .as_str()
            .unwrap()
            .contains("AlteraControle")
    );

    let r = editor.request(GotoDefinition::METHOD, at(2, 4));
    let locations = r.response_result.unwrap();
    assert_eq!(
        locations[0]["uri"],
        crate::form::uri_from_path(&model.join("Base_Structure.json")).as_str()
    );
    assert_eq!(locations[0]["range"]["start"]["line"], 2);

    // Fora de regra, no JSON em si, não há resposta.
    let r = editor.request(HoverRequest::METHOD, at(0, 2));
    assert!(r.response_result.unwrap().is_null());

    // As referências da função atravessam os JSON do modelo.
    let base_uri = crate::form::uri_from_path(&model.join("Base_Structure.json"));
    let mut params = at(2, 4);
    params["context"] = json!({ "includeDeclaration": true });
    let r = editor.request(References::METHOD, params);
    let refs = r.response_result.unwrap();
    let mut found: Vec<_> = refs
        .as_array()
        .unwrap()
        .iter()
        .map(|l| {
            (
                l["uri"].as_str().unwrap() == base_uri.as_str(),
                l["range"]["start"]["line"].as_u64().unwrap(),
            )
        })
        .collect();
    found.sort();
    assert_eq!(found, [(false, 2), (true, 1), (true, 2)]);

    // Renomear troca nos dois arquivos e recusa nome que já existe no modelo.
    let rename = |editor: &mut Editor, name: &str| {
        let mut params = at(2, 4);
        params["newName"] = json!(name);
        editor.request(Rename::METHOD, params)
    };
    let r = rename(&mut editor, "Total");
    let changes = r.response_result.unwrap()["changes"]
        .as_object()
        .unwrap()
        .clone();
    assert_eq!(changes[base_uri.as_str()].as_array().unwrap().len(), 2);
    assert_eq!(changes[uri.as_str()].as_array().unwrap().len(), 1);
    let r = rename(&mut editor, "aTxt");
    assert!(r.response_result.is_err());
    // Função do ERP continua sem renomear.
    let r = editor.request(PrepareRenameRequest::METHOD, at(3, 5));
    assert!(r.response_result.unwrap().is_null());
    editor.stop();
    std::fs::remove_dir_all(&base).unwrap();
}

#[test]
fn sincronizacao_incremental_em_json_de_modelo() {
    let base = std::env::temp_dir().join(format!("senior-lsp-incr-{}", std::process::id()));
    let model = base.join("Modelos/M1.GER");
    std::fs::create_dir_all(&model).unwrap();
    let header = r#"{ "children": [ { "rule": { "prop_name": "SOnPrint", "lines": [
  "Definir Alfa aTxt;",
  "Inexistente(1);"
] } } ] }"#;
    let header_path = model.join("Cabecalho.json");
    std::fs::write(&header_path, header).unwrap();
    let uri = crate::form::uri_from_path(&header_path);

    let (editor, _) = Editor::start(None);
    editor.open(&uri, 1, header);
    let d = editor.diagnostics();
    assert_eq!(d.diagnostics.len(), 1);
    assert_eq!(d.diagnostics[0].range.start.line, 2);

    // Troca a chamada desconhecida por um `definir`, no texto do JSON.
    editor.change_ranges(&uri, 2, &[(2, 3, 2, 18, "Definir Alfa aOutra;")]);
    let d = editor.diagnostics();
    assert_eq!(d.version, Some(2));
    assert!(d.diagnostics.is_empty());
    editor.stop();
    std::fs::remove_dir_all(&base).unwrap();
}

#[test]
fn entradas_de_modelo_de_relatorio() {
    let base = std::env::temp_dir().join(format!("senior-lsp-entradas-{}", std::process::id()));
    let model = base.join("Modelos/M1.GER");
    std::fs::create_dir_all(&model).unwrap();
    let structure = r#"{ "entrance": [
  { "sytem_varName": "ECodEmp", "description": "Empresa", "type_var": 1, "size": 0 }
], "children": [ { "classname": "TSFormula", "name": "FTotal" } ] }"#;
    let structure_path = model.join("Base_Structure.json");
    std::fs::write(&structure_path, structure).unwrap();
    let header = r#"{ "children": [ { "rule": { "prop_name": "SOnPrint", "lines": [
  "Definir Alfa aTxt;",
  "aTxt = ECodEmp;",
  "Se (ECodEmp = 1) { }",
  "Se (FTotal > 0) { }"
] } } ] }"#;
    let header_path = model.join("Cabecalho.json");
    std::fs::write(&header_path, header).unwrap();
    let uri = crate::form::uri_from_path(&header_path);

    let (mut editor, _) = Editor::start(None);
    editor.open(&uri, 1, header);
    let d = editor.diagnostics();
    let lines: Vec<_> = d.diagnostics.iter().map(|d| d.range.start.line).collect();
    // A entrada vale como variável numérica, sem `definir`.
    assert_eq!(lines, [2], "{:?}", d.diagnostics);

    let at = |line: u32, character: u32| json!({ "textDocument": { "uri": uri }, "position": { "line": line, "character": character } });
    let r = editor.request(HoverRequest::METHOD, at(3, 8));
    let hover = r.response_result.unwrap();
    let text = hover["contents"]["value"].as_str().unwrap();
    assert!(text.contains("numero ECodEmp"), "{text}");
    assert!(text.contains("Entrada do relatório"), "{text}");

    let r = editor.request(GotoDefinition::METHOD, at(3, 8));
    let locations = r.response_result.unwrap();
    assert_eq!(
        locations[0]["uri"],
        crate::form::uri_from_path(&structure_path).as_str()
    );
    assert_eq!(locations[0]["range"]["start"]["line"], 1);

    let mut params = at(3, 8);
    params["context"] = json!({ "includeDeclaration": true });
    let r = editor.request(References::METHOD, params);
    let refs = r.response_result.unwrap();
    assert_eq!(refs.as_array().unwrap().len(), 3);

    // O nome da entrada é o do cadastro no modelo, então não se renomeia pela regra.
    let r = editor.request(PrepareRenameRequest::METHOD, at(3, 8));
    assert!(r.response_result.unwrap().is_null());

    // O controle de fórmula também vale como variável.
    let r = editor.request(HoverRequest::METHOD, at(4, 8));
    let hover = r.response_result.unwrap();
    let text = hover["contents"]["value"].as_str().unwrap();
    assert!(text.contains("Controle de fórmula do relatório"), "{text}");
    assert!(text.contains("numero FTotal"), "{text}");
    let r = editor.request(GotoDefinition::METHOD, at(4, 8));
    assert_eq!(r.response_result.unwrap()[0]["range"]["start"]["line"], 2);
    let r = editor.request(PrepareRenameRequest::METHOD, at(4, 8));
    assert!(r.response_result.unwrap().is_null());
    editor.stop();
    std::fs::remove_dir_all(&base).unwrap();
}

/// Códigos dos diagnósticos publicados, para conferir a troca de tipo pela chamada a uma função
/// que só existe na tela (SEN052 fora dela).
fn codes(params: &PublishDiagnosticsParams) -> Vec<String> {
    params
        .diagnostics
        .iter()
        .filter_map(|d| match &d.code {
            Some(lsp_types::NumberOrString::String(code)) => Some(code.clone()),
            _ => None,
        })
        .collect()
}

const TELA: &str = "AbrirTelaSGI(\"F000\");";

#[test]
fn arquivo_solto_com_a_linguagem_e_analisado_e_troca_de_tipo() {
    let (mut editor, _) = Editor::start(None);
    let solto = "untitled:Untitled-1";
    editor.open(solto, 1, TELA);
    assert_eq!(codes(&editor.diagnostics()), ["SEN052"]);

    let tipo = editor.request("senior-lsp/tipoRegra", json!({ "uri": solto }));
    assert_eq!(
        tipo.response_result.unwrap(),
        json!({ "tipo": "comum", "fixo": false })
    );

    let actions = editor.request(
        lsp_types::request::CodeActionRequest::METHOD,
        json!({ "textDocument": { "uri": solto },
                "range": { "start": { "line": 0, "character": 0 },
                           "end": { "line": 0, "character": 0 } },
                "context": { "diagnostics": [] } }),
    );
    // Só as ações de troca de tipo, que são comandos. As correções vêm como edição.
    let actions: Vec<serde_json::Value> = actions
        .response_result
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .filter(|a| a["command"].is_string())
        .cloned()
        .collect();
    let titles: Vec<_> = actions
        .iter()
        .map(|a| a["title"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        titles,
        [
            "Tratar como regra de tela SGI",
            "Tratar como regra de modelo de relatório"
        ]
    );

    let tela = actions[0]["arguments"].clone();
    let response = editor.request(
        lsp_types::request::ExecuteCommand::METHOD,
        json!({ "command": "senior-lsp.tipoRegra", "arguments": tela }),
    );
    assert!(response.response_result.is_ok());
    assert!(codes(&editor.diagnostics()).is_empty());

    // A escolha vale nas mudanças e depois de reabrir.
    editor.change(solto, 2, TELA);
    assert!(codes(&editor.diagnostics()).is_empty());
    editor.close(solto);
    editor.diagnostics();
    editor.open(solto, 3, TELA);
    assert!(codes(&editor.diagnostics()).is_empty());
    editor.stop();
}

#[test]
fn tipo_padrao_vale_para_arquivo_solto_e_nao_para_rule_txt() {
    let (editor, _) = Editor::start_with(None, json!({ "tipo_padrao": "tela" }));
    editor.open("untitled:Untitled-1", 1, TELA);
    assert!(codes(&editor.diagnostics()).is_empty());
    editor.open(RULE, 1, TELA);
    assert_eq!(codes(&editor.diagnostics()), ["SEN052"]);
    editor.stop();
}

#[test]
fn configuracao_nova_troca_o_tipo_padrao_sem_reiniciar() {
    let (editor, _) = Editor::start(None);
    let solto = "untitled:Untitled-1";
    editor.open(solto, 1, TELA);
    assert_eq!(codes(&editor.diagnostics()), ["SEN052"]);
    editor.open(RULE, 1, TELA);
    assert_eq!(codes(&editor.diagnostics()), ["SEN052"]);

    // Os dois abertos são analisados de novo, e só o arquivo solto muda de tipo.
    editor.notify(
        DidChangeConfiguration::METHOD,
        json!({ "settings": { "tipo_padrao": "tela" } }),
    );
    let mut depois = [editor.diagnostics(), editor.diagnostics()];
    depois.sort_by(|a, b| a.uri.as_str().cmp(b.uri.as_str()));
    assert_eq!(depois[0].uri.as_str(), RULE);
    assert_eq!(codes(&depois[0]), ["SEN052"]);
    assert_eq!(depois[1].uri.as_str(), solto);
    assert!(codes(&depois[1]).is_empty());

    // O mesmo valor, uma opção que não veio e um aviso sem opções não refazem nada.
    for settings in [json!({ "tipo_padrao": "tela" }), json!({}), json!(null)] {
        editor.notify(
            DidChangeConfiguration::METHOD,
            json!({ "settings": settings }),
        );
    }
    editor.notify(DidChangeConfiguration::METHOD, json!({}));
    editor.quiet();

    // Opção fora do formato vira aviso, como no initialize, e vale o tipo comum.
    editor.notify(
        DidChangeConfiguration::METHOD,
        json!({ "settings": { "tipo_padrao": "identificador" } }),
    );
    let aviso = loop {
        if let Message::Notification(n) = editor.recv()
            && n.method == lsp_types::notification::LogMessage::METHOD
        {
            break n.params["message"].as_str().unwrap().to_owned();
        }
    };
    assert_eq!(
        aviso,
        "senior-lsp: a opção tipo_padrao = \"identificador\" não é comum, tela nem relatorio, e vale regra comum."
    );
    let mut depois = [editor.diagnostics(), editor.diagnostics()];
    depois.sort_by(|a, b| a.uri.as_str().cmp(b.uri.as_str()));
    assert_eq!(codes(&depois[1]), ["SEN052"]);
    editor.stop();
}

#[test]
fn tipo_da_pasta_de_tela_nao_troca() {
    let (mut editor, _) = Editor::start(None);
    let tela = "file:///x/Formul%C3%A1rios%20SGI/F1/rule.txt";
    editor.open(tela, 1, TELA);
    assert!(codes(&editor.diagnostics()).is_empty());
    let actions = editor.request(
        lsp_types::request::CodeActionRequest::METHOD,
        json!({ "textDocument": { "uri": tela },
                "range": { "start": { "line": 0, "character": 0 },
                           "end": { "line": 0, "character": 0 } },
                "context": { "diagnostics": [] } }),
    );
    assert_eq!(actions.response_result.unwrap(), json!([]));
    let response = editor.request(
        lsp_types::request::ExecuteCommand::METHOD,
        json!({ "command": "senior-lsp.tipoRegra", "arguments": [tela, "comum"] }),
    );
    assert_eq!(
        response.response_result.unwrap_err().code,
        ErrorCode::InvalidParams as i32
    );
    editor.stop();
}

#[test]
fn ajuda_de_assinatura_mostra_o_parametro_atual() {
    let (mut editor, _) = Editor::start(None);
    let text = "Definir Funcao Soma(Numero A, Numero B);\nIntParaAlfa(1, \nSoma(1, ";
    editor.open(RULE, 1, text);
    editor.diagnostics();
    let help = |editor: &mut Editor, line: u32, character: u32| {
        editor
            .request(
                lsp_types::request::SignatureHelpRequest::METHOD,
                json!({ "textDocument": { "uri": RULE },
                        "position": { "line": line, "character": character } }),
            )
            .response_result
            .unwrap()
    };
    let erp = help(&mut editor, 1, 15);
    assert!(
        erp["signatures"][0]["label"]
            .as_str()
            .unwrap()
            .contains("IntParaAlfa(")
    );
    assert_eq!(erp["activeParameter"], 1);
    let local = help(&mut editor, 2, 8);
    assert_eq!(
        local["signatures"][0]["label"],
        "Definir Funcao Soma(Numero A, Numero B)"
    );
    assert_eq!(local["signatures"][0]["parameters"][1]["label"], "Numero B");
    assert_eq!(local["activeParameter"], 1);
    assert_eq!(help(&mut editor, 0, 0), json!(null));
    editor.stop();
}

#[test]
fn destaque_semantico_classifica_cada_nome() {
    let (mut editor, _) = Editor::start(None);
    let text = "Definir Funcao Soma(Numero A);\n\
                definir alfa aTxt;\n\
                definir cursor cur;\n\
                IntParaAlfa(DatSis, aTxt);\n\
                Soma(1);\n\
                aTxt = cur.NomEmp;\n\
                funcao Soma(Numero A); { A = 1; }";
    editor.open(RULE, 1, text);
    editor.diagnostics();
    let response = editor.request(
        lsp_types::request::SemanticTokensFullRequest::METHOD,
        json!({ "textDocument": { "uri": RULE } }),
    );
    let data: Vec<u32> =
        serde_json::from_value(response.response_result.unwrap()["data"].clone()).unwrap();
    // Volta do formato relativo para (texto, tipo, modificadores).
    let tipos = [
        "function",
        "variable",
        "parameter",
        "property",
        "struct",
        "class",
    ];
    let lines: Vec<&str> = text.lines().collect();
    let (mut line, mut col) = (0usize, 0usize);
    let mut found = Vec::new();
    for t in data.chunks(5) {
        if t[0] > 0 {
            line += t[0] as usize;
            col = t[1] as usize;
        } else {
            col += t[1] as usize;
        }
        let name = &lines[line][col..col + t[2] as usize];
        found.push(format!("{name} {} {}", tipos[t[3] as usize], t[4]));
    }
    assert_eq!(
        found,
        [
            "Soma function 1",
            "A parameter 1",
            "aTxt variable 1",
            "cur variable 1",
            "IntParaAlfa function 2",
            "DatSis variable 2",
            "aTxt variable 0",
            "Soma function 0",
            "aTxt variable 0",
            "cur variable 0",
            "NomEmp property 0",
            "Soma function 1",
            "A parameter 1",
            "A parameter 0",
        ]
    );
    editor.stop();
}

#[test]
fn destaca_as_ocorrencias_do_nome() {
    let (mut editor, _) = Editor::start(None);
    let text = "Definir Funcao Soma(Numero A);\n\
                definir alfa aTxt;\n\
                IntParaAlfa(1, aTxt);\n\
                IntParaAlfa(2, aTxt);\n\
                Soma(1);\n\
                funcao Soma(Numero A); { A = 1; }";
    editor.open(RULE, 1, text);
    editor.diagnostics();
    let mut at = |line: u32, character: u32| -> Vec<String> {
        let response = editor.request(
            lsp_types::request::DocumentHighlightRequest::METHOD,
            json!({ "textDocument": { "uri": RULE },
                    "position": { "line": line, "character": character } }),
        );
        let list: Vec<lsp_types::DocumentHighlight> =
            serde_json::from_value(response.response_result.unwrap()).unwrap();
        list.iter()
            .map(|h| {
                let kind = match h.kind.unwrap() {
                    lsp_types::DocumentHighlightKind::WRITE => "escrita",
                    lsp_types::DocumentHighlightKind::READ => "leitura",
                    _ => "texto",
                };
                format!("{}:{} {kind}", h.range.start.line, h.range.start.character)
            })
            .collect()
    };
    // Variável, pelo uso.
    assert_eq!(at(2, 16), ["1:13 escrita", "2:15 leitura", "3:15 leitura"]);
    // Função da regra, pela declaração, marca a implementação e a chamada.
    assert_eq!(at(0, 16), ["0:15 escrita", "4:0 leitura", "5:7 escrita"]);
    // Função do ERP, que o arquivo não define.
    assert_eq!(at(2, 3), ["2:0 texto", "3:0 texto"]);
    editor.stop();
}

/// A correção que cria o `definir` no ponto, com o título e o texto inserido.
fn define_fix(editor: &mut Editor, line: u32, character: u32) -> Option<(String, String, u32)> {
    let response = editor.request(
        lsp_types::request::CodeActionRequest::METHOD,
        json!({ "textDocument": { "uri": RULE },
                "range": { "start": { "line": line, "character": character },
                           "end": { "line": line, "character": character } },
                "context": { "diagnostics": [] } }),
    );
    let actions = response.response_result.unwrap();
    let fix = actions
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["kind"] == "quickfix")?;
    let edit = &fix["edit"]["changes"][RULE][0];
    Some((
        fix["title"].as_str().unwrap().to_owned(),
        edit["newText"].as_str().unwrap().to_owned(),
        edit["range"]["start"]["line"].as_u64().unwrap() as u32,
    ))
}

#[test]
fn correcao_cria_o_definir_com_o_tipo_do_uso() {
    let (mut editor, _) = Editor::start(None);
    let text = "definir alfa aA;\n\
                aA = \"x\";\n\
                aTxt = aA + \"y\";\n\
                IntParaAlfa(1, saida);\n\
                nTotal = nTotal + 1;\n\
                dHoje = DatSis;\n\
                VSCodEmp = 1;";
    editor.open(RULE, 1, text);
    editor.diagnostics();
    let fix = |editor: &mut Editor, line| define_fix(editor, line, 1);
    assert_eq!(
        fix(&mut editor, 2),
        Some((
            "definir alfa aTxt;".into(),
            "definir alfa aTxt;\n".into(),
            1
        ))
    );
    assert_eq!(fix(&mut editor, 3), None, "a chamada, não o argumento");
    assert_eq!(
        define_fix(&mut editor, 3, 16).map(|f| f.0),
        Some("definir alfa saida;".into())
    );
    assert_eq!(
        fix(&mut editor, 4).map(|f| f.0),
        Some("definir numero nTotal;".into())
    );
    assert_eq!(
        fix(&mut editor, 5).map(|f| f.0),
        Some("definir data dHoje;".into())
    );
    assert_eq!(fix(&mut editor, 6), None, "variável de identificador");
    assert_eq!(fix(&mut editor, 1), None, "já definida");
    editor.stop();
}

#[test]
fn nomes_dos_parametros_na_chamada() {
    let (mut editor, _) = Editor::start(None);
    let text = "Definir Funcao Soma(Numero A, Numero B);\n\
                definir alfa aTxt; definir numero Origem;\n\
                IntParaAlfa(1, aTxt);\n\
                IntParaAlfa(Origem, aTxt);\n\
                Soma(1, 2);\n\
                AlfaParaInt(aTxt, Origem);";
    editor.open(RULE, 1, text);
    editor.diagnostics();
    let response = editor.request(
        lsp_types::request::InlayHintRequest::METHOD,
        json!({ "textDocument": { "uri": RULE },
                "range": { "start": { "line": 0, "character": 0 },
                           "end": { "line": 99, "character": 0 } } }),
    );
    let hints: Vec<lsp_types::InlayHint> =
        serde_json::from_value(response.response_result.unwrap()).unwrap();
    let found: Vec<String> = hints
        .iter()
        .map(|h| {
            let lsp_types::InlayHintLabel::String(label) = &h.label else {
                unreachable!()
            };
            format!("{}:{} {label}", h.position.line, h.position.character)
        })
        .collect();
    // O argumento com o mesmo nome do parâmetro fica sem dica.
    assert_eq!(
        found,
        [
            "2:12 Origem:",
            "2:15 end Retorno:",
            "3:20 end Retorno:",
            "4:5 A:",
            "4:8 B:",
            "5:12 Origem:",
            "5:18 end Retorno:",
        ]
    );
    editor.stop();
}

#[test]
fn trechos_para_recolher() {
    let (mut editor, _) = Editor::start(None);
    let text = "Definir Funcao F();\n\
                definir alfa a;\n\
                definir numero n;\n\
                /* comentário\n\
                   de duas linhas */\n\
                se (n = 1) {\n\
                  a = \"x\";\n\
                }\n\
                funcao F(); {\n\
                  n = 2;\n\
                }\n";
    editor.open(RULE, 1, text);
    editor.diagnostics();
    let response = editor.request(
        lsp_types::request::FoldingRangeRequest::METHOD,
        json!({ "textDocument": { "uri": RULE } }),
    );
    let ranges: Vec<lsp_types::FoldingRange> =
        serde_json::from_value(response.response_result.unwrap()).unwrap();
    let found: Vec<String> = ranges
        .iter()
        .map(|r| format!("{}-{} {:?}", r.start_line, r.end_line, r.kind))
        .collect();
    assert_eq!(
        found,
        [
            "0-2 Some(Imports)",
            "3-4 Some(Comment)",
            "5-6 None",
            "8-10 None",
            "8-9 None",
        ]
    );
    editor.stop();
}

/// Rótulos do completar no ponto.
fn completion_labels(editor: &mut Editor, line: u32, character: u32) -> Vec<String> {
    let response = editor.request(
        lsp_types::request::Completion::METHOD,
        json!({ "textDocument": { "uri": RULE },
                "position": { "line": line, "character": character } }),
    );
    let items: Vec<lsp_types::CompletionItem> =
        serde_json::from_value(response.response_result.unwrap()).unwrap();
    let mut labels: Vec<String> = items.into_iter().map(|i| i.label).collect();
    labels.sort();
    labels
}

#[test]
fn completar_depois_do_ponto() {
    let (mut editor, _) = Editor::start(None);
    let text = "definir cursor cur;\n\
                definir lista lst;\n\
                cur.SQL \"SELECT E070EMP.CodEmp, E070EMP.NomEmp FROM E070EMP\";\n\
                lst.AdicionarCampo(\"Email\", alfa);\n\
                cur.\n\
                lst.Pri\n\
                lst.Em\n\
                x.";
    editor.open(RULE, 1, text);
    editor.diagnostics();
    let cursor = completion_labels(&mut editor, 4, 4);
    for esperado in [
        "AbrirCursor",
        "Achou",
        "CODEMP",
        "NOMEMP",
        "SQL",
        "UsaAbrangencia",
    ] {
        assert!(
            cursor.contains(&esperado.to_owned()),
            "{esperado} em {cursor:?}"
        );
    }
    assert!(!cursor.contains(&"AdicionarCampo".to_owned()));
    assert_eq!(completion_labels(&mut editor, 5, 7), ["Primeiro"]);
    assert_eq!(completion_labels(&mut editor, 6, 6), ["Email"]);
    assert!(completion_labels(&mut editor, 7, 2).is_empty());
    editor.stop();
}

/// Aplica a ação de título começando com `title` no ponto e devolve o texto resultante.
#[test]
fn correcao_rapida_tira_a_coluna_que_a_regra_nao_le() {
    let (mut editor, _) = Editor::start(None);
    let text = "definir cursor c; definir numero n;\n\
                c.SQL \"SELECT A, B, \\\n              C, D FROM T\";\n\
                n = c.A + c.C;\n";
    editor.open(RULE, 1, text);
    editor.diagnostics();
    // A do meio leva a vírgula de depois e a emenda de linha, e a última a vírgula de antes.
    let meio = apply_fix(&mut editor, text, 1, 17, "Tirar B do SELECT");
    assert!(meio.contains("\"SELECT A, C, D FROM T\""), "{meio}");
    let ultima = apply_fix(&mut editor, text, 2, 17, "Tirar D do SELECT");
    assert!(ultima.contains("              C FROM T\""), "{ultima}");
}

#[test]
fn correcao_rapida_troca_pelo_nome_parecido() {
    let (mut editor, _) = Editor::start(None);
    let text = "definir numero n; definir alfa a;\nIntParaAlfaa(n, a);\n";
    editor.open(RULE, 1, text);
    let diagnostics = editor.diagnostics().diagnostics;
    let code = lsp_types::NumberOrString::String("SEN052".to_owned());
    let message = &diagnostics
        .iter()
        .find(|d| d.code.as_ref() == Some(&code))
        .unwrap()
        .message;
    assert!(
        message.ends_with("Você quis dizer IntParaAlfa?"),
        "{message}"
    );
    let trocada = apply_fix(&mut editor, text, 1, 3, "Trocar por IntParaAlfa");
    assert!(trocada.contains("\nIntParaAlfa(n, a);"), "{trocada}");
}

#[test]
fn tipo_dos_itens_do_completar() {
    // Função é função, o resto é variável, e o rótulo não entra.
    let text = "definir numero nValor;\ndefinir funcao nFazer();\nfuncao nFazer(); { }\n\
                nRotulo:\nn\n";
    let (mut editor, _) = Editor::start(None);
    editor.open(RULE, 1, text);
    let response = editor.request(
        lsp_types::request::Completion::METHOD,
        json!({ "textDocument": { "uri": RULE }, "position": { "line": 4, "character": 1 } }),
    );
    let items: Vec<lsp_types::CompletionItem> =
        serde_json::from_value(response.response_result.unwrap()).unwrap();
    let mut found: Vec<_> = items
        .into_iter()
        .filter(|i| i.label.starts_with('n'))
        .map(|i| (i.label, i.kind))
        .collect();
    found.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        found,
        [
            (
                "nFazer".to_owned(),
                Some(lsp_types::CompletionItemKind::FUNCTION)
            ),
            (
                "nValor".to_owned(),
                Some(lsp_types::CompletionItemKind::VARIABLE)
            ),
        ]
    );
    editor.stop();
}

#[test]
fn modelos_no_completar_so_com_editor_que_aceita_snippets() {
    let text = "definir numero n;\nenq\nn = 1;\n";
    let snippets = |editor: &mut Editor| {
        let response = editor.request(
            lsp_types::request::Completion::METHOD,
            json!({ "textDocument": { "uri": RULE }, "position": { "line": 1, "character": 3 } }),
        );
        let items: Vec<lsp_types::CompletionItem> =
            serde_json::from_value(response.response_result.unwrap()).unwrap();
        items
            .into_iter()
            .filter(|i| i.kind == Some(lsp_types::CompletionItemKind::SNIPPET))
            .collect::<Vec<_>>()
    };
    let (mut editor, _) = Editor::start_with(None, json!({ "snippetSupport": true }));
    editor.open(RULE, 1, text);
    let found = snippets(&mut editor);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].label, "enquanto");
    assert!(found[0].detail.is_some());
    // Logo depois das palavras da linguagem.
    assert_eq!(found[0].sort_text.as_deref(), Some("3enquanto~"));
    assert_eq!(
        found[0].insert_text_format,
        Some(lsp_types::InsertTextFormat::SNIPPET)
    );
    assert!(
        found[0]
            .insert_text
            .as_deref()
            .unwrap()
            .contains("${1:condicao}")
    );
    let (mut editor, _) = Editor::start(None);
    editor.open(RULE, 1, text);
    assert!(snippets(&mut editor).is_empty());
}

#[test]
fn corrigir_o_arquivo_aplica_so_as_correcoes_seguras() {
    let (mut editor, _) = Editor::start(None);
    let text = "definir alfa aSobra;\ndefinir cursor c; definir numero n; definir alfa a;\n\
                c.SQL \"SELECT A, B, C FROM T\";\nn = c.A;\na = 'x';\nx = n > 1;\n";
    editor.open(RULE, 1, text);
    editor.diagnostics();
    let fixed = apply_fix(&mut editor, text, 0, 0, "Corrigir o arquivo");
    // Sai o definir sem uso, sai B e C fica para a próxima vez, porque leva a mesma vírgula. O
    // apóstrofo vira maiúsculo, e a comparação sem parênteses (um erro, não uma limpeza) fica.
    assert_eq!(
        fixed,
        "definir cursor c; definir numero n; definir alfa a;\n\
         c.SQL \"SELECT A, C FROM T\";\nn = c.A;\na = 'X';\nx = n > 1;\n"
    );
}

#[test]
fn corrigir_o_arquivo_deixa_o_que_esta_escondido() {
    // O aviso escondido pela diretiva não é corrigido, e o mesmo aviso em outra linha é.
    let (mut editor, _) = Editor::start(None);
    let text = "definir cursor c; definir numero n; definir alfa a;\n\
                @ senior-lsp-disable-next-line SEN076 @\n\
                c.SQL \"SELECT A, B FROM T\";\nn = c.A;\n\
                @ senior-lsp-disable-next-line SEN064 @\n\
                a = 'x';\na = 'y';\n";
    editor.open(RULE, 1, text);
    editor.diagnostics();
    let fixed = apply_fix(&mut editor, text, 0, 0, "Corrigir o arquivo");
    assert_eq!(fixed, text.replace("'y'", "'Y'"));
}

fn apply_fix(editor: &mut Editor, text: &str, line: u32, character: u32, title: &str) -> String {
    let response = editor.request(
        lsp_types::request::CodeActionRequest::METHOD,
        json!({ "textDocument": { "uri": RULE },
                "range": { "start": { "line": line, "character": character },
                           "end": { "line": line, "character": character } },
                "context": { "diagnostics": [] } }),
    );
    let actions: Vec<lsp_types::CodeActionOrCommand> =
        serde_json::from_value(response.response_result.unwrap()).unwrap();
    let actions: Vec<lsp_types::CodeAction> = actions
        .into_iter()
        .filter_map(|a| match a {
            lsp_types::CodeActionOrCommand::CodeAction(a) => Some(a),
            lsp_types::CodeActionOrCommand::Command(_) => None,
        })
        .collect();
    let action = actions
        .iter()
        .find(|a| a.title.starts_with(title))
        .unwrap_or_else(|| {
            panic!(
                "sem \"{title}\" em {:?}",
                actions.iter().map(|a| &a.title).collect::<Vec<_>>()
            )
        });
    let mut edits = action.edit.as_ref().unwrap().changes.as_ref().unwrap()[&uri(RULE)].clone();
    let offset = |p: lsp_types::Position| {
        text.split_inclusive('\n')
            .take(p.line as usize)
            .map(str::len)
            .sum::<usize>()
            + p.character as usize
    };
    edits.sort_by_key(|e| std::cmp::Reverse(offset(e.range.start)));
    let mut out = text.to_owned();
    for e in edits {
        out.replace_range(offset(e.range.start)..offset(e.range.end), &e.new_text);
    }
    out
}

#[test]
fn correcoes_dos_avisos() {
    let (mut editor, _) = Editor::start(None);
    let text = "definir alfa aUsada;\n\
                definir alfa aSobra; definir numero n;\n\
                n = aUsada > 1;\n\
                n = 'a';\n\
                definir cursor cur;\n  \
                SQL_UsarSQLSenior2(cur, 0);\n\
                Calcula(aUsada, 2);\n";
    editor.open(RULE, 1, text);
    editor.diagnostics();
    let fixed = |editor: &mut Editor, line, character, title| {
        apply_fix(editor, text, line, character, title)
    };
    assert!(
        fixed(&mut editor, 1, 15, "Apagar a definição de aSobra")
            .contains("\ndefinir numero n;\nn = aUsada")
    );
    assert!(fixed(&mut editor, 2, 11, "Pôr a comparação").contains("n = (aUsada > 1);"));
    assert!(fixed(&mut editor, 3, 5, "Trocar por 'A'").contains("n = 'A';"));
    assert!(
        fixed(&mut editor, 5, 4, "Acrescentar SQL_UsarAbrangencia")
            .contains("  SQL_UsarAbrangencia(cur, 0);\n  SQL_UsarSQLSenior2(cur, 0);")
    );
    let declarada = fixed(&mut editor, 6, 2, "Declarar a função Calcula");
    assert!(
        declarada.contains("definir funcao Calcula(alfa aUsada, numero Param2);\n"),
        "{declarada}"
    );
    assert!(
        declarada
            .ends_with("Calcula(aUsada, 2);\n\nfuncao Calcula(alfa aUsada, numero Param2); {\n}\n"),
        "{declarada}"
    );
    editor.stop();
}

/// Pede o `codeLens/resolve` de cada lente, como o editor faz com as que estão na tela.
fn resolve_lenses(
    editor: &mut Editor,
    lenses: Vec<lsp_types::CodeLens>,
) -> Vec<lsp_types::CodeLens> {
    lenses
        .into_iter()
        .map(|lens| {
            let response = editor.request(
                lsp_types::request::CodeLensResolve::METHOD,
                serde_json::to_value(lens).unwrap(),
            );
            serde_json::from_value(response.response_result.unwrap()).unwrap()
        })
        .collect()
}

#[test]
fn contagem_de_referencias_das_funcoes() {
    let (mut editor, _) = Editor::start(None);
    let text = "Definir Funcao Soma(Numero A);\n\
                Definir Funcao SoDeclarada();\n\
                Soma(1);\n\
                Soma(2);\n\
                funcao Soma(Numero A); { A = 1; }\n\
                funcao SemUso(); { }";
    editor.open(RULE, 1, text);
    editor.diagnostics();
    let response = editor.request(
        lsp_types::request::CodeLensRequest::METHOD,
        json!({ "textDocument": { "uri": RULE } }),
    );
    let lenses: Vec<lsp_types::CodeLens> =
        serde_json::from_value(response.response_result.unwrap()).unwrap();
    // A lista vem sem comando, que sai no resolve.
    assert!(lenses.iter().all(|l| l.command.is_none()));
    let lenses = resolve_lenses(&mut editor, lenses);
    let found: Vec<String> = lenses
        .iter()
        .map(|l| {
            let command = l.command.as_ref().unwrap();
            assert_eq!(command.command, "senior-lsp.mostrarReferencias");
            format!("{} {}", l.range.start.line, command.title)
        })
        .collect();
    assert_eq!(
        found,
        ["1 0 referências", "4 2 referências", "5 0 referências"]
    );
    editor.stop();
}

#[test]
fn lentes_contam_os_usos_nas_regras_seguintes_do_formulario() {
    let base = std::env::temp_dir().join(format!("senior-lsp-lentes-{}", std::process::id()));
    let form = base.join("Formulários SGI/interface/F1");
    std::fs::create_dir_all(form.join("actions/A1")).unwrap();
    std::fs::create_dir_all(form.join("actions/A2")).unwrap();
    let root = form.join("rule.txt");
    let text = "Definir Funcao Soma(Numero A);\n\
                Definir Funcao Outra();\n\
                Soma(1);\n\
                funcao Soma(Numero A); { A = 1; }\n\
                funcao Outra(); { }";
    std::fs::write(&root, text).unwrap();
    let a1 = form.join("actions/A1/rule.txt");
    // O `x.Soma` é campo, e a `Outra` da segunda ação é a função que ela mesma define, então não
    // contam.
    std::fs::write(&a1, "Soma(2);\nsoma(3);\nx.Soma = 1;").unwrap();
    std::fs::write(
        form.join("actions/A2/rule.txt"),
        "definir funcao Outra();\nOutra();\nSoma(4);",
    )
    .unwrap();
    let uri = crate::form::uri_from_path(&root);

    let (mut editor, _) = Editor::start(None);
    editor.open(&uri, 1, text);
    editor.diagnostics();
    let lenses = |editor: &mut Editor| -> Vec<(u32, String, Vec<String>)> {
        let response = editor.request(
            lsp_types::request::CodeLensRequest::METHOD,
            json!({ "textDocument": { "uri": uri } }),
        );
        let lenses: Vec<lsp_types::CodeLens> =
            serde_json::from_value(response.response_result.unwrap()).unwrap();
        resolve_lenses(editor, lenses)
            .into_iter()
            .map(|l| {
                let command = l.command.unwrap();
                let locations: Vec<lsp_types::Location> =
                    serde_json::from_value(command.arguments.unwrap()[2].clone()).unwrap();
                let places = locations
                    .iter()
                    .map(|l| {
                        let file = l.uri.as_str().rsplit('/').nth(1).unwrap().to_owned();
                        format!("{file}:{}", l.range.start.line)
                    })
                    .collect();
                (l.range.start.line, command.title, places)
            })
            .collect()
    };
    // As chamadas do arquivo vêm primeiro, e depois as das regras seguintes, na ordem delas.
    assert_eq!(
        lenses(&mut editor),
        [
            (
                3,
                "4 referências".to_owned(),
                vec![
                    "F1:2".to_owned(),
                    "A1:0".into(),
                    "A1:1".into(),
                    "A2:2".into()
                ]
            ),
            (4, "0 referências".to_owned(), vec![]),
        ]
    );

    // A regra seguinte mudou no disco, e a lente acompanha.
    std::thread::sleep(Duration::from_millis(30));
    std::fs::write(&a1, "Outra();").unwrap();
    assert_eq!(
        lenses(&mut editor),
        [
            (
                3,
                "2 referências".to_owned(),
                vec!["F1:2".to_owned(), "A2:2".into()]
            ),
            (4, "1 referência".to_owned(), vec!["A1:0".to_owned()]),
        ]
    );
    editor.stop();
    std::fs::remove_dir_all(&base).unwrap();
}

#[test]
fn ir_para_a_regra_da_porta_do_web_service() {
    let base = std::env::temp_dir().join(format!("senior-lsp-ws-{}", std::process::id()));
    let porta = base.join("Web Services/interno/com.empresa.vendas/Calcular");
    std::fs::create_dir_all(&porta).unwrap();
    std::fs::write(porta.join("Rule.txt"), "").unwrap();
    let regra = base.join("regras/R1.LSP/Rule.txt");
    std::fs::create_dir_all(regra.parent().unwrap()).unwrap();
    let regra_uri = crate::form::uri_from_path(&regra);

    let (mut editor, _) = Editor::start(None);
    editor.open(&regra_uri, 1, "Definir interno.com.empresa.vendas.Calcular ws;\nDefinir interno.com.empresa.vendas.Outra ws2;");
    editor.diagnostics();
    let mut go = |line: u32, character: u32| {
        let response = editor.request(
            GotoDefinition::METHOD,
            json!({ "textDocument": { "uri": regra_uri },
                    "position": { "line": line, "character": character } }),
        );
        response.response_result.unwrap()
    };
    let found = go(0, 20);
    assert_eq!(
        found[0]["uri"],
        crate::form::uri_from_path(&porta.join("Rule.txt"))
    );
    // Porta que não está na exportação.
    assert_eq!(go(1, 20), json!([]));
    editor.stop();
    std::fs::remove_dir_all(&base).unwrap();
}

#[test]
fn ir_para_a_implementacao_e_de_volta() {
    let (mut editor, _) = Editor::start(None);
    let text = "Definir Funcao Soma(Numero A);\n\
                Definir Funcao SemChamada();\n\
                Soma(1);\n\
                funcao Soma(Numero A); { A = 1; }\n\
                funcao SemChamada(); { }";
    editor.open(RULE, 1, text);
    editor.diagnostics();
    let mut go = |line: u32, character: u32| -> Vec<u32> {
        let response = editor.request(
            lsp_types::request::GotoImplementation::METHOD,
            json!({ "textDocument": { "uri": RULE },
                    "position": { "line": line, "character": character } }),
        );
        let locations: Vec<lsp_types::Location> =
            serde_json::from_value(response.response_result.unwrap()).unwrap();
        locations.iter().map(|l| l.range.start.line).collect()
    };
    assert_eq!(go(0, 16), [3], "da declaração para a funcao");
    assert_eq!(go(2, 1), [3], "da chamada para a funcao");
    assert_eq!(go(3, 8), [0], "da funcao de volta");
    assert_eq!(go(1, 16), [4], "sem chamada nenhuma");
    editor.stop();
}

#[test]
fn parametros_da_porta_do_web_service() {
    let base = std::env::temp_dir().join(format!("senior-lsp-ws-port-{}", std::process::id()));
    let porta = base.join("Web Services/interno/com.empresa.vendas/Consultar");
    std::fs::create_dir_all(&porta).unwrap();
    std::fs::write(porta.join("Rule.txt"), "").unwrap();
    // O gerenciador grava o Port.json em cp1252, por isso o "ç" vai como um byte só.
    let json = b"{\"name\":\"Consultar\",\"description\":\"Consulta pre\xe7o\",\"params\":[\
        {\"name\":\"CodEmp\",\"kind\":\"pkIn\",\"type\":\"ptInteger\",\"help\":\"Empresa\"},\
        {\"name\":\"tbItens\",\"kind\":\"pkOut\",\"type\":\"ptComplexSet\",\"columns\":[\
          {\"name\":\"CodPro\",\"kind\":\"pkOut\",\"type\":\"ptString\"}]},\
        {\"name\":\"PerCom\",\"kind\":\"pkOut\",\"type\":\"ptDouble\"}]}";
    std::fs::write(porta.join("Port.json"), json).unwrap();
    let regra = base.join("regras/R1.LSP/Rule.txt");
    std::fs::create_dir_all(regra.parent().unwrap()).unwrap();
    let regra_uri = crate::form::uri_from_path(&regra);

    let (mut editor, _) = Editor::start(None);
    let text = "Definir interno.com.empresa.vendas.Consultar ws;\nws.\nws.tbItens[1].\n";
    editor.open(&regra_uri, 1, text);
    editor.diagnostics();
    let mut labels = |line: u32, character: u32| -> Vec<String> {
        let response = editor.request(
            lsp_types::request::Completion::METHOD,
            json!({ "textDocument": { "uri": regra_uri },
                    "position": { "line": line, "character": character } }),
        );
        let items: Vec<lsp_types::CompletionItem> =
            serde_json::from_value(response.response_result.unwrap()).unwrap();
        let mut l: Vec<String> = items.into_iter().map(|i| i.label).collect();
        l.sort();
        l
    };
    assert_eq!(
        labels(1, 3),
        [
            "CodEmp",
            "ErroExecucao",
            "Executar",
            "ModoExecucao",
            "PerCom",
            "Senha",
            "Token",
            "Usuario",
            "tbItens"
        ]
    );
    assert_eq!(
        labels(2, 14),
        [
            "CodPro",
            "CriarLinha",
            "ExcluirLinha",
            "LinhaAtual",
            "QtdLinhas"
        ]
    );
    let hover = editor.request(
        HoverRequest::METHOD,
        json!({ "textDocument": { "uri": regra_uri },
                "position": { "line": 0, "character": 20 } }),
    );
    let value = hover.response_result.unwrap()["contents"]["value"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(value.contains("Consulta preço"), "{value}");
    assert!(
        value.contains("Entrada\n\n- `CodEmp` (numero, Empresa)"),
        "{value}"
    );
    assert!(value.contains("- `tbItens` (conjunto)"), "{value}");
    editor.stop();
    std::fs::remove_dir_all(&base).unwrap();
}

#[test]
fn parametro_que_nao_esta_na_porta() {
    let base = std::env::temp_dir().join(format!("senior-lsp-ws-diag-{}", std::process::id()));
    let porta = base.join("Web Services/interno/com.empresa.vendas/Consultar");
    std::fs::create_dir_all(&porta).unwrap();
    std::fs::write(
        porta.join("Port.json"),
        "{\"params\":[{\"name\":\"CodEmp\",\"kind\":\"pkIn\",\"type\":\"ptInteger\"},\
         {\"name\":\"tbItens\",\"kind\":\"pkOut\",\"type\":\"ptComplexSet\",\"columns\":[\
         {\"name\":\"CodPro\",\"kind\":\"pkOut\",\"type\":\"ptString\"}]}]}",
    )
    .unwrap();
    let regra = base.join("regras/R1.LSP/Rule.txt");
    std::fs::create_dir_all(regra.parent().unwrap()).unwrap();
    let regra_uri = crate::form::uri_from_path(&regra);

    let (editor, _) = Editor::start(None);
    let text = "Definir interno.com.empresa.vendas.Consultar ws;\n\
                definir alfa a;\n\
                ws.codemp = 1;\n\
                ws.ModoExecucao = 1;\n\
                ws.Executar();\n\
                se (ws.ErroExecucao <> \"\") { a = \"x\"; }\n\
                ws.CodRep = 2;\n\
                a = ws.tbItens[1].CodPro;\n\
                a = ws.tbItens[1].Nada;\n\
                Mensagem(Retorna, a);";
    editor.open(&regra_uri, 1, text);
    let found: Vec<String> = editor
        .diagnostics()
        .diagnostics
        .iter()
        .filter(|d| d.code == Some(lsp_types::NumberOrString::String("SEN069".into())))
        .map(|d| format!("{} {}", d.range.start.line, d.message))
        .collect();
    assert_eq!(
        found,
        [
            "6 CodRep não é parâmetro da porta no Port.json da exportação.",
            "8 Nada não é parâmetro do conjunto tbItens no Port.json da exportação.",
        ]
    );
    editor.stop();
    std::fs::remove_dir_all(&base).unwrap();
}

#[test]
fn web_service_fora_da_exportacao_e_visto_quando_ela_chega() {
    let base = std::env::temp_dir().join(format!("senior-lsp-ws-falta-{}", std::process::id()));
    let regra = base.join("regras/R1.LSP/Rule.txt");
    std::fs::create_dir_all(regra.parent().unwrap()).unwrap();
    let uri = crate::form::uri_from_path(&regra);
    let text = "Definir interno.com.empresa.vendas.Consultar ws;\n\
                ws.CodEmp = 1;\n\
                ws.Nada = 2;\n\
                ws.Executar();";
    let sen069 = |editor: &Editor| -> Vec<u32> {
        editor
            .diagnostics()
            .diagnostics
            .iter()
            .filter(|d| d.code == Some(lsp_types::NumberOrString::String("SEN069".into())))
            .map(|d| d.range.start.line)
            .collect()
    };

    // Sem a porta na exportação nada é conferido, e a resposta fica guardada entre as análises.
    let (editor, _) = Editor::start(None);
    editor.open(&uri, 1, text);
    assert!(sen069(&editor).is_empty());
    editor.change(&uri, 2, text);
    assert!(sen069(&editor).is_empty());

    // A porta chegou na exportação, primeiro só a pasta e depois o `Port.json`.
    let porta = base.join("Web Services/interno/com.empresa.vendas/Consultar");
    std::thread::sleep(Duration::from_millis(30));
    std::fs::create_dir_all(&porta).unwrap();
    editor.change(&uri, 3, text);
    assert!(sen069(&editor).is_empty());
    std::thread::sleep(Duration::from_millis(30));
    std::fs::write(
        porta.join("Port.json"),
        "{\"params\":[{\"name\":\"CodEmp\",\"kind\":\"pkIn\",\"type\":\"ptInteger\"}]}",
    )
    .unwrap();
    editor.change(&uri, 4, text);
    assert_eq!(sen069(&editor), [2]);

    // A porta mudou, e depois saiu da exportação.
    std::thread::sleep(Duration::from_millis(30));
    std::fs::write(
        porta.join("Port.json"),
        "{\"params\":[{\"name\":\"CodEmp\",\"kind\":\"pkIn\",\"type\":\"ptInteger\"},\
         {\"name\":\"Nada\",\"kind\":\"pkIn\",\"type\":\"ptInteger\"}]}",
    )
    .unwrap();
    editor.change(&uri, 5, text);
    assert!(sen069(&editor).is_empty());
    std::fs::write(porta.join("Port.json"), "{\"params\":[]}").unwrap();
    editor.change(&uri, 6, text);
    assert_eq!(sen069(&editor), [1, 2]);
    std::thread::sleep(Duration::from_millis(30));
    std::fs::remove_dir_all(base.join("Web Services")).unwrap();
    editor.change(&uri, 7, text);
    assert!(sen069(&editor).is_empty());
    editor.stop();
    std::fs::remove_dir_all(&base).unwrap();
}

#[test]
fn hierarquia_de_chamadas() {
    let (mut editor, _) = Editor::start(None);
    let text = "Definir Funcao A();\n\
                Definir Funcao B();\n\
                Definir Funcao C();\n\
                A();\n\
                funcao A(); { B(); C(); B(); }\n\
                funcao B(); { C(); IntParaAlfa(1, x); }\n\
                funcao C(); { }";
    editor.open(RULE, 1, text);
    editor.diagnostics();
    let prepare = editor.request(
        lsp_types::request::CallHierarchyPrepare::METHOD,
        json!({ "textDocument": { "uri": RULE },
                "position": { "line": 2, "character": 15 } }),
    );
    let items: Vec<lsp_types::CallHierarchyItem> =
        serde_json::from_value(prepare.response_result.unwrap()).unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(
        items[0].selection_range.start.line, 6,
        "vai para a funcao C"
    );
    let c = items[0].clone();

    let incoming = editor.request(
        lsp_types::request::CallHierarchyIncomingCalls::METHOD,
        json!({ "item": c }),
    );
    let incoming: Vec<lsp_types::CallHierarchyIncomingCall> =
        serde_json::from_value(incoming.response_result.unwrap()).unwrap();
    let callers: Vec<_> = incoming
        .iter()
        .map(|i| (i.from.name.clone(), i.from_ranges.len()))
        .collect();
    assert_eq!(callers, [("A".to_owned(), 1), ("B".to_owned(), 1)]);

    let a = incoming[0].from.clone();
    let outgoing = editor.request(
        lsp_types::request::CallHierarchyOutgoingCalls::METHOD,
        json!({ "item": a }),
    );
    let outgoing: Vec<lsp_types::CallHierarchyOutgoingCall> =
        serde_json::from_value(outgoing.response_result.unwrap()).unwrap();
    let called: Vec<_> = outgoing
        .iter()
        .map(|o| (o.to.name.clone(), o.from_ranges.len()))
        .collect();
    assert_eq!(called, [("B".to_owned(), 2), ("C".to_owned(), 1)]);

    // Quem chama A é o corpo principal da regra.
    let incoming = editor.request(
        lsp_types::request::CallHierarchyIncomingCalls::METHOD,
        json!({ "item": a }),
    );
    let incoming: Vec<lsp_types::CallHierarchyIncomingCall> =
        serde_json::from_value(incoming.response_result.unwrap()).unwrap();
    assert_eq!(incoming.len(), 1);
    assert_eq!(incoming[0].from.kind, lsp_types::SymbolKind::FILE);
    editor.stop();
}

#[test]
fn analisa_a_pasta_inteira_quando_ligado() {
    let base = std::env::temp_dir().join(format!("senior-lsp-pasta-{}", std::process::id()));
    let com_erro = base.join("regras/R1.LSP/Rule.txt");
    let certa = base.join("regras/R2.LSP/Rule.txt");
    std::fs::create_dir_all(com_erro.parent().unwrap()).unwrap();
    std::fs::create_dir_all(certa.parent().unwrap()).unwrap();
    std::fs::write(&com_erro, "x = ;").unwrap();
    std::fs::write(&certa, "definir alfa a;\na = \"x\";\nMensagem(Retorna, a);").unwrap();
    std::fs::write(base.join("regras/LEIAME.txt"), "x = ;").unwrap();
    let folder = crate::form::uri_from_path(&base);
    let erro_uri = crate::form::uri_from_path(&com_erro);

    // Desligado, nada é publicado sem abrir, nem quando o arquivo muda no disco.
    let (editor, _) = Editor::start_with(
        None,
        json!({ "workspaceFolders": [{ "uri": folder, "name": "x" }] }),
    );
    editor.quiet();
    editor.notify(
        lsp_types::notification::DidChangeWatchedFiles::METHOD,
        json!({ "changes": [{ "uri": erro_uri, "type": 2 }] }),
    );
    editor.quiet();
    editor.stop();

    let (editor, _) = Editor::start_with(
        None,
        json!({ "analisar_pasta": true, "workspaceFolders": [{ "uri": folder, "name": "x" }] }),
    );
    // Só o arquivo com problema é publicado. O que não tem nada não manda lista vazia.
    let d = editor.diagnostics();
    assert_eq!(d.uri.as_str(), erro_uri);
    assert!(!d.diagnostics.is_empty());
    editor.quiet();

    // Fechar um arquivo aberto volta aos diagnósticos do disco.
    editor.open(&erro_uri, 1, "x = 1;");
    assert!(editor.diagnostics().diagnostics.is_empty());
    // Aberto, o arquivo que muda no disco continua com o texto do editor.
    editor.notify(
        lsp_types::notification::DidChangeWatchedFiles::METHOD,
        json!({ "changes": [{ "uri": erro_uri, "type": 2 }] }),
    );
    editor.quiet();
    editor.close(&erro_uri);
    assert!(!editor.diagnostics().diagnostics.is_empty());

    // O arquivo mudou no disco.
    std::fs::write(&com_erro, "x = 1;").unwrap();
    editor.notify(
        lsp_types::notification::DidChangeWatchedFiles::METHOD,
        json!({ "changes": [{ "uri": erro_uri, "type": 2 }] }),
    );
    assert!(editor.diagnostics().diagnostics.is_empty());
    editor.stop();
    std::fs::remove_dir_all(&base).unwrap();
}

#[test]
fn panico_num_arquivo_da_pasta_nao_para_a_analise() {
    let base = std::env::temp_dir().join(format!("senior-lsp-pasta-panico-{}", std::process::id()));
    let rule = |name: &str| base.join(format!("regras/{name}.LSP/Rule.txt"));
    let (um, dois, tres) = (rule("R1"), rule("R2"), rule("R3"));
    for path in [&um, &dois, &tres] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    }
    // A regra com a marca de teste dá pânico na análise, as outras têm um erro cada.
    let panico = format!("definir numero nDois;\n@ {PANIC} @\nx = ;");
    std::fs::write(&um, "definir numero nUm;\nx = ;").unwrap();
    std::fs::write(&dois, &panico).unwrap();
    std::fs::write(&tres, "definir numero nTres;\nx = ;").unwrap();
    let folder = crate::form::uri_from_path(&base);
    let uri = |path: &std::path::Path| crate::form::uri_from_path(path);

    // O servidor sobe, publica as outras e avisa no log do editor da que ficou de fora.
    let options =
        json!({ "analisar_pasta": true, "workspaceFolders": [{ "uri": folder, "name": "x" }] });
    let (mut editor, _) = Editor::start_with(None, options);
    let mut published = Vec::new();
    let mut logs = Vec::new();
    while published.len() < 2 || logs.is_empty() {
        match editor.recv() {
            Message::Notification(n) if n.method == PublishDiagnostics::METHOD => {
                let p: PublishDiagnosticsParams = serde_json::from_value(n.params).unwrap();
                assert!(!p.diagnostics.is_empty());
                published.push(p.uri.as_str().to_owned());
            }
            Message::Notification(n) if n.method == "window/logMessage" => {
                logs.push(n.params["message"].as_str().unwrap().to_owned());
            }
            _ => {}
        }
    }
    editor.quiet();
    published.sort();
    assert_eq!(published, [uri(&um), uri(&tres)]);
    assert_eq!(logs.len(), 1);
    // O caminho como o servidor escreve, com as barras do sistema.
    let caminho = crate::form::path_from_uri(&uri(&dois)).unwrap();
    assert!(logs[0].contains(&caminho.display().to_string()), "{logs:?}");
    assert!(logs[0].contains("pânico de teste"), "{logs:?}");
    let names = |editor: &mut Editor| {
        let mut names: Vec<_> = workspace_symbols(editor, "n")
            .into_iter()
            .map(|s| s.0)
            .collect();
        names.sort();
        names
    };
    assert_eq!(names(&mut editor), ["nTres", "nUm"]);

    // A regra passa a ser entendida, e os erros e as definições dela entram.
    std::fs::write(&dois, "definir numero nDois;\nx = ;").unwrap();
    let changed = json!({ "changes": [{ "uri": uri(&dois), "type": 2 }] });
    editor.notify(
        lsp_types::notification::DidChangeWatchedFiles::METHOD,
        changed.clone(),
    );
    let d = editor.diagnostics();
    assert_eq!(d.uri.as_str(), uri(&dois));
    assert!(!d.diagnostics.is_empty());
    assert_eq!(names(&mut editor), ["nDois", "nTres", "nUm"]);

    // Volta a dar pânico. Os erros e as definições de antes não valem mais e saem.
    std::fs::write(&dois, &panico).unwrap();
    editor.notify(
        lsp_types::notification::DidChangeWatchedFiles::METHOD,
        changed,
    );
    let d = editor.diagnostics();
    assert_eq!(d.uri.as_str(), uri(&dois));
    assert!(d.diagnostics.is_empty());
    let log = loop {
        if let Message::Notification(n) = editor.recv()
            && n.method == "window/logMessage"
        {
            break n.params["message"].as_str().unwrap().to_owned();
        }
    };
    assert!(log.contains("pânico de teste"), "{log}");
    assert_eq!(names(&mut editor), ["nTres", "nUm"]);
    editor.stop();
    std::fs::remove_dir_all(&base).unwrap();
}

#[test]
fn panico_ao_ler_as_definicoes_nao_para_a_busca_de_simbolos() {
    let base =
        std::env::temp_dir().join(format!("senior-lsp-simbolos-panico-{}", std::process::id()));
    let (um, dois) = (
        base.join("regras/R1.LSP/Rule.txt"),
        base.join("regras/R2.LSP/Rule.txt"),
    );
    for path in [&um, &dois] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    }
    std::fs::write(&um, "definir numero nUm;").unwrap();
    std::fs::write(&dois, format!("definir numero nDois;\n@ {PANIC} @")).unwrap();
    let folder = crate::form::uri_from_path(&base);
    let options = json!({ "workspaceFolders": [{ "uri": folder, "name": "x" }] });
    let (mut editor, _) = Editor::start_with(None, options);
    let names = |editor: &mut Editor| -> Vec<String> {
        workspace_symbols(editor, "n")
            .into_iter()
            .map(|s| s.0)
            .collect()
    };
    assert_eq!(names(&mut editor), ["nUm"]);
    // O pânico da primeira mudança não impede a leitura da segunda.
    std::fs::write(&um, "definir numero nUmNovo;").unwrap();
    let changes = [&dois, &um].map(|p| json!({ "uri": crate::form::uri_from_path(p), "type": 2 }));
    editor.notify(
        lsp_types::notification::DidChangeWatchedFiles::METHOD,
        json!({ "changes": changes }),
    );
    assert_eq!(names(&mut editor), ["nUmNovo"]);
    editor.stop();
    std::fs::remove_dir_all(&base).unwrap();
}

#[test]
fn uri_do_editor_vale_para_o_arquivo_aberto_em_outra_forma() {
    let base = std::env::temp_dir().join(format!("senior-lsp-uri-cliente-{}", std::process::id()));
    let form = base.join("Formulários SGI/interface/F (1)");
    let raiz = form.join("rule.txt");
    let acao = form.join("actions/A1/rule.txt");
    std::fs::create_dir_all(acao.parent().unwrap()).unwrap();
    let definicao = "definir funcao Atualiza(numero p);\nfuncao Atualiza(numero p); { y = p; }\n";
    std::fs::write(&raiz, format!("{definicao}x = ;")).unwrap();
    std::fs::write(&acao, "Atualiza(1);").unwrap();
    // A forma do servidor, antes de o editor abrir, e a do editor, que não codifica os parênteses
    // nem o `:` do drive, como o `pathToFileURL` do Node.
    let do_servidor = crate::form::uri_from_path(&raiz);
    let do_editor = do_servidor
        .replace("%28", "(")
        .replace("%29", ")")
        .replace("%3A", ":");
    assert_ne!(do_servidor, do_editor);
    let folder = crate::form::uri_from_path(&base);
    let (mut editor, _) = Editor::start_with(
        None,
        json!({ "analisar_pasta": true, "workspaceFolders": [{ "uri": folder, "name": "x" }] }),
    );
    let d = editor.diagnostics();
    assert_eq!(d.uri.as_str(), do_servidor);
    assert!(!d.diagnostics.is_empty());

    // Aberto pelo editor, o erro do disco some da forma do servidor e vale a do editor.
    editor.open(&do_editor, 1, definicao);
    let d = editor.diagnostics();
    assert_eq!(d.uri.as_str(), do_servidor);
    assert!(d.diagnostics.is_empty());
    let d = editor.diagnostics();
    assert_eq!(d.uri.as_str(), do_editor);
    assert!(d.diagnostics.is_empty(), "{:?}", d.diagnostics);
    // A regra aberta que muda no disco continua com o texto do editor, sem publicar a do disco.
    editor.notify(
        lsp_types::notification::DidChangeWatchedFiles::METHOD,
        json!({ "changes": [{ "uri": do_editor, "type": 2 }] }),
    );
    editor.quiet();

    // A definição na regra de cima volta na URI com que o editor a abriu.
    let acao_uri = crate::form::uri_from_path(&acao);
    editor.open(&acao_uri, 1, "Atualiza(1);");
    assert!(editor.diagnostics().diagnostics.is_empty());
    let at =
        json!({ "textDocument": { "uri": acao_uri }, "position": { "line": 0, "character": 2 } });
    let r = editor.request(GotoDefinition::METHOD, at);
    let locations = r.response_result.unwrap();
    assert_eq!(locations[0]["uri"], do_editor.as_str());
    let found = workspace_symbols(&mut editor, "atualiza");
    assert!(!found.is_empty());
    let response = editor.request("workspace/symbol", json!({ "query": "atualiza" }));
    let symbols: Vec<lsp_types::SymbolInformation> =
        serde_json::from_value(response.response_result.unwrap()).unwrap();
    assert!(symbols.iter().all(|s| s.location.uri.as_str() == do_editor));

    // Fechada, volta o erro do disco, na URI do editor.
    editor.close(&do_editor);
    let d = editor.diagnostics();
    assert_eq!(d.uri.as_str(), do_editor);
    assert!(!d.diagnostics.is_empty());
    editor.quiet();
    editor.stop();
    std::fs::remove_dir_all(&base).unwrap();
}

#[test]
fn versao_do_erp_escolhe_o_catalogo_de_identificadores() {
    // O SEN113 só é conferido com todos os códigos da diretiva no catálogo, e o catálogo de teste
    // da 5.0.0.0 não tem o CPR-420APROC01.
    let text = "@ senior-lsp-identificador CPR-420APROC01 @\nx = E070EMP.CodEmp;";
    let (base, config, uri) = pasta_com_config(
        "versao-erp",
        r#"{ "erpVersion": "5.0.0.0" }"#,
        "regras/R1.LSP/Rule.txt",
        text,
    );
    let sen113 = |d: &PublishDiagnosticsParams| {
        d.diagnostics
            .iter()
            .any(|d| d.code == Some(lsp_types::NumberOrString::String("SEN113".into())))
    };

    // Na análise da pasta e no arquivo aberto vale o catálogo da versão do `senior-lsp.json`.
    let folder = crate::form::uri_from_path(&base);
    let options =
        json!({ "analisar_pasta": true, "workspaceFolders": [{ "uri": folder, "name": "x" }] });
    let (editor, _) = Editor::start_with(None, options);
    editor.quiet();
    editor.open(&uri, 1, text);
    assert!(!sen113(&editor.diagnostics()));

    // Com a versão nova, o arquivo aberto é remontado com o catálogo dela.
    std::fs::write(&config, r#"{ "erpVersion": "5.10.4.139" }"#).unwrap();
    config_mudou(&editor, &config);
    let d = editor.diagnostics();
    assert_eq!(d.uri.as_str(), uri);
    assert!(sen113(&d), "{d:?}");
    editor.stop();

    // Sem o arquivo aberto, a análise da pasta também usa o catálogo da versão nova.
    let options =
        json!({ "analisar_pasta": true, "workspaceFolders": [{ "uri": folder, "name": "x" }] });
    let (editor, _) = Editor::start_with(None, options);
    assert!(sen113(&editor.diagnostics()));
    editor.stop();
    std::fs::remove_dir_all(&base).unwrap();
}

#[test]
fn modelo_que_muda_no_disco_e_analisado_de_novo() {
    let base = std::env::temp_dir().join(format!("senior-lsp-modelo-disco-{}", std::process::id()));
    let model = base.join("Modelos/M1.GER/Detalhe.json");
    std::fs::create_dir_all(model.parent().unwrap()).unwrap();
    let json =
        |line: &str| format!(r#"{{"rule": {{"prop_name": "SOnPrint", "lines": ["{line}"]}}}}"#);
    std::fs::write(&model, json("x = ;")).unwrap();
    let folder = crate::form::uri_from_path(&base);
    let uri = crate::form::uri_from_path(&model);
    let (editor, _) = Editor::start_with(
        None,
        json!({ "analisar_pasta": true, "workspaceFolders": [{ "uri": folder, "name": "x" }] }),
    );
    let d = editor.diagnostics();
    assert_eq!(d.uri.as_str(), uri);
    assert!(!d.diagnostics.is_empty());
    std::fs::write(&model, json("x = 1;")).unwrap();
    editor.notify(
        lsp_types::notification::DidChangeWatchedFiles::METHOD,
        json!({ "changes": [{ "uri": uri, "type": 2 }] }),
    );
    let d = editor.diagnostics();
    assert_eq!(d.uri.as_str(), uri);
    assert!(d.diagnostics.is_empty(), "{:?}", d.diagnostics);
    // Aberto, o modelo que muda no disco continua com o texto do editor.
    editor.open(&uri, 1, &json("x = 1;"));
    assert!(editor.diagnostics().diagnostics.is_empty());
    std::fs::write(&model, json("x = ;")).unwrap();
    editor.notify(
        lsp_types::notification::DidChangeWatchedFiles::METHOD,
        json!({ "changes": [{ "uri": uri, "type": 2 }] }),
    );
    editor.quiet();
    editor.stop();
    std::fs::remove_dir_all(&base).unwrap();
}

#[test]
fn cada_json_do_modelo_e_analisado_com_o_proprio_texto() {
    let base = std::env::temp_dir().join(format!("senior-lsp-modelo-dois-{}", std::process::id()));
    let dir = base.join("Modelos/M1.GER");
    std::fs::create_dir_all(&dir).unwrap();
    let json =
        |line: &str| format!(r#"{{"rule": {{"prop_name": "SOnPrint", "lines": ["{line}"]}}}}"#);
    let (com_erro, certo) = (dir.join("Cabecalho.json"), dir.join("Detalhe.json"));
    // Com o erro mais adiante no arquivo, a posição só sai certa pelo texto do próprio JSON.
    let texto = format!(
        r#"{{"titulo": "Cabeçalho do relatório", "r": {}}}"#,
        json("x = ;")
    );
    std::fs::write(&com_erro, &texto).unwrap();
    std::fs::write(&certo, json("x = 1;")).unwrap();
    let folder = crate::form::uri_from_path(&base);
    let (editor, _) = Editor::start_with(
        None,
        json!({ "analisar_pasta": true, "workspaceFolders": [{ "uri": folder, "name": "x" }] }),
    );
    let uri = crate::form::uri_from_path(&com_erro);
    let da_pasta = editor.diagnostics();
    assert_eq!(da_pasta.uri.as_str(), uri);
    assert!(!da_pasta.diagnostics.is_empty());
    editor.quiet();
    // Os mesmos diagnósticos, nas mesmas posições, do arquivo aberto no editor.
    editor.open(&uri, 1, &texto);
    assert_eq!(editor.diagnostics().diagnostics, da_pasta.diagnostics);
    editor.stop();
    std::fs::remove_dir_all(&base).unwrap();
}

#[test]
fn panico_ao_montar_o_modelo_tira_so_os_arquivos_fechados() {
    let base =
        std::env::temp_dir().join(format!("senior-lsp-modelo-panico-{}", std::process::id()));
    let dir = base.join("Modelos/M1.GER");
    std::fs::create_dir_all(&dir).unwrap();
    // Os dois JSON têm a marca, então a montagem dá pânico com qualquer um deles primeiro.
    let json = format!(
        r#"{{"marca": "{PANIC}", "rule": {{"prop_name": "SOnPrint", "lines": ["x = ;"]}}}}"#
    );
    let (fechado, aberto) = (dir.join("Cabecalho.json"), dir.join("Detalhe.json"));
    std::fs::write(&fechado, &json).unwrap();
    std::fs::write(&aberto, &json).unwrap();
    let folder = crate::form::uri_from_path(&base);
    let (editor, _) = Editor::start_with(
        None,
        json!({ "workspaceFolders": [{ "uri": folder, "name": "x" }] }),
    );
    let aberto_uri = crate::form::uri_from_path(&aberto);
    editor.open(&aberto_uri, 1, &json);
    assert!(!editor.diagnostics().diagnostics.is_empty());

    // Ligar a análise da pasta monta o modelo, que dá pânico. Só o arquivo fechado fica de fora,
    // e o aberto continua com o texto e os diagnósticos do editor.
    editor.notify(
        DidChangeConfiguration::METHOD,
        json!({ "settings": { "analisar_pasta": true } }),
    );
    let log = loop {
        if let Message::Notification(n) = editor.recv()
            && n.method == "window/logMessage"
        {
            break n.params["message"].as_str().unwrap().to_owned();
        }
    };
    let caminho = crate::form::path_from_uri(&crate::form::uri_from_path(&fechado)).unwrap();
    assert!(log.contains(&caminho.display().to_string()), "{log}");
    assert!(log.contains("pânico de teste"), "{log}");
    editor.quiet();
    editor.stop();
    std::fs::remove_dir_all(&base).unwrap();
}

#[test]
fn configuracao_nova_liga_e_desliga_a_analise_da_pasta() {
    let base = std::env::temp_dir().join(format!("senior-lsp-liga-{}", std::process::id()));
    let fechada = base.join("regras/R1.LSP/Rule.txt");
    let aberta = base.join("regras/R2.LSP/Rule.txt");
    std::fs::create_dir_all(fechada.parent().unwrap()).unwrap();
    std::fs::create_dir_all(aberta.parent().unwrap()).unwrap();
    std::fs::write(&fechada, "x = ;").unwrap();
    std::fs::write(&aberta, "x = 1;").unwrap();
    let folder = crate::form::uri_from_path(&base);
    let fechada_uri = crate::form::uri_from_path(&fechada);
    let aberta_uri = crate::form::uri_from_path(&aberta);

    let (editor, _) = Editor::start_with(
        None,
        json!({ "workspaceFolders": [{ "uri": folder, "name": "x" }] }),
    );
    editor.open(&aberta_uri, 1, "y = ;");
    assert_eq!(editor.diagnostics().uri.as_str(), aberta_uri);
    editor.quiet();

    // Ligar analisa a pasta. O arquivo aberto vale pelo texto do editor e não é publicado de novo.
    editor.notify(
        DidChangeConfiguration::METHOD,
        json!({ "settings": { "analisar_pasta": true } }),
    );
    let d = editor.diagnostics();
    assert_eq!(d.uri.as_str(), fechada_uri);
    assert!(!d.diagnostics.is_empty());
    editor.quiet();

    // Desligar limpa só o arquivo fechado.
    editor.notify(
        DidChangeConfiguration::METHOD,
        json!({ "settings": { "analisar_pasta": false } }),
    );
    let d = editor.diagnostics();
    assert_eq!(d.uri.as_str(), fechada_uri);
    assert!(d.diagnostics.is_empty());
    editor.quiet();

    // Com a análise desligada, fechar o arquivo limpa os diagnósticos em vez de ler o disco.
    editor.close(&aberta_uri);
    assert!(editor.diagnostics().diagnostics.is_empty());
    editor.stop();
    std::fs::remove_dir_all(&base).unwrap();
}

#[test]
fn regras_de_relatorio_separadas_do_json() {
    let base = std::env::temp_dir().join(format!("senior-lsp-separadas-{}", std::process::id()));
    let model = base.join("Modelos/M1.GER");
    let regras = model.join("regras");
    std::fs::create_dir_all(&regras).unwrap();
    std::fs::write(
        model.join("Base_Structure.json"),
        r#"{ "entrance": [
  { "sytem_varName": "ECodEmp", "description": "Empresa", "type_var": 1, "size": 0 }
], "function_rule": { "rule": { "prop_name": "SFunctionRule", "lines": "regras/Base_Structure.SFunctionRule.txt" } } }"#,
    )
    .unwrap();
    let funcoes = regras.join("Base_Structure.SFunctionRule.txt");
    std::fs::write(
        &funcoes,
        "Definir Funcao Dobro(Numero end N);\r\nfuncao Dobro(Numero end N); { N = N * 2; }\r\n",
    )
    .unwrap();
    std::fs::write(
        model.join("Cabecalho.json"),
        r#"{ "children": [ { "name": "Campo01", "rule": { "prop_name": "SOnPrint", "lines": "regras/Cabecalho.Campo01.SOnPrint.txt" } } ] }"#,
    )
    .unwrap();
    let campo = regras.join("Cabecalho.Campo01.SOnPrint.txt");
    let texto = "Definir Numero nValor;\r\nnValor = ECodEmp;\r\nDobro(nValor);\r\nNaoExiste();\r\n";
    std::fs::write(&campo, texto).unwrap();
    let uri = crate::form::uri_from_path(&campo);

    let (mut editor, _) = Editor::start(None);
    editor.open(&uri, 1, texto);
    // Só a função inexistente. A entrada e a função da outra regra do modelo valem aqui.
    let codes: Vec<_> = codes(&editor.diagnostics());
    assert_eq!(codes, ["SEN052"]);

    let r = editor.request(
        GotoDefinition::METHOD,
        json!({ "textDocument": { "uri": uri }, "position": { "line": 2, "character": 1 } }),
    );
    let locations = r.response_result.unwrap();
    assert_eq!(
        locations[0]["uri"],
        crate::form::uri_from_path(&funcoes).as_str()
    );

    // O tipo vem da pasta e não troca.
    let tipo = editor.request("senior-lsp/tipoRegra", json!({ "uri": uri }));
    assert_eq!(
        tipo.response_result.unwrap(),
        json!({ "tipo": "relatorio", "fixo": true })
    );
    editor.stop();
    std::fs::remove_dir_all(&base).unwrap();
}

#[test]
fn selecao_expandida() {
    let (mut editor, _) = Editor::start(None);
    let text = "definir numero n;\nse (n > 1) {\n    n = n + 1;\n}";
    editor.open(RULE, 1, text);
    editor.diagnostics();
    let response = editor.request(
        lsp_types::request::SelectionRangeRequest::METHOD,
        json!({ "textDocument": { "uri": RULE },
                "positions": [{ "line": 2, "character": 9 }] }),
    );
    let ranges: Vec<lsp_types::SelectionRange> =
        serde_json::from_value(response.response_result.unwrap()).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    let mut steps = Vec::new();
    let mut current = Some(&ranges[0]);
    while let Some(r) = current {
        let (s, e) = (r.range.start, r.range.end);
        let piece = if s.line == e.line {
            lines[s.line as usize][s.character as usize..e.character as usize].to_owned()
        } else {
            format!("linhas {}-{}", s.line, e.line)
        };
        steps.push(piece);
        current = r.parent.as_deref();
    }
    assert_eq!(steps[0], "n");
    assert_eq!(steps[1], "n + 1");
    assert!(
        steps.contains(&"n = n + 1;".to_owned()) || steps.contains(&"n = n + 1".to_owned()),
        "{steps:?}"
    );
    assert!(steps.iter().any(|s| s == "linhas 1-3"), "{steps:?}");
    editor.stop();
}

#[test]
fn link_do_json_para_a_regra_separada() {
    let base = std::env::temp_dir().join(format!("senior-lsp-link-{}", std::process::id()));
    let model = base.join("Modelos/M1.GER");
    std::fs::create_dir_all(model.join("regras")).unwrap();
    let json = "{ \"before_print\": { \"rule\": {\n    \"prop_name\": \"SOnBeforePrint\",\n    \"lines\": \"regras/Cabecalho.SOnBeforePrint.txt\"\n} } }";
    let path = model.join("Cabecalho.json");
    std::fs::write(&path, json).unwrap();
    let uri = crate::form::uri_from_path(&path);
    let (mut editor, _) = Editor::start(None);
    editor.open_as(&uri, "json", 1, json);
    editor.diagnostics();
    let response = editor.request(
        lsp_types::request::DocumentLinkRequest::METHOD,
        json!({ "textDocument": { "uri": uri } }),
    );
    let links: Vec<lsp_types::DocumentLink> =
        serde_json::from_value(response.response_result.unwrap()).unwrap();
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].range.start, lsp_types::Position::new(2, 14));
    assert_eq!(
        links[0].target.as_ref().unwrap().as_str(),
        crate::form::uri_from_path(&model.join("regras/Cabecalho.SOnBeforePrint.txt"))
    );
    editor.stop();
    std::fs::remove_dir_all(&base).unwrap();
}

#[test]
fn informacao_relacionada_dos_avisos() {
    let (editor, _) = Editor::start(None);
    let text = "Definir Funcao F(Numero p);\n\
                definir numero x;\n\
                x = p;\n\
                F(1);\n\
                funcao F(Numero p); { x = p; }\n\
                x = 2;";
    editor.open(RULE, 1, text);
    let d = editor.diagnostics();
    let related = |code: &str| {
        d.diagnostics
            .iter()
            .find(|d| d.code == Some(lsp_types::NumberOrString::String(code.into())))
            .and_then(|d| d.related_information.clone())
            .map(|r| (r[0].message.clone(), r[0].location.range.start.line))
    };
    assert_eq!(related("SEN063"), Some(("Parâmetro p".into(), 0)));
    assert_eq!(related("SEN061"), Some(("Função F".into(), 4)));
    editor.stop();
}

/// Nomes, tipos e contêineres devolvidos pela busca de símbolos do workspace.
fn workspace_symbols(
    editor: &mut Editor,
    query: &str,
) -> Vec<(String, lsp_types::SymbolKind, String)> {
    let response = editor.request("workspace/symbol", json!({ "query": query }));
    let symbols: Vec<lsp_types::SymbolInformation> =
        serde_json::from_value(response.response_result.unwrap()).unwrap();
    symbols
        .into_iter()
        .map(|s| (s.name, s.kind, s.container_name.unwrap_or_default()))
        .collect()
}

#[test]
fn busca_simbolos_nas_regras_da_pasta() {
    use lsp_types::SymbolKind as K;
    let base = std::env::temp_dir().join(format!("senior-lsp-simbolos-{}", std::process::id()));
    let r1 = base.join("regras/CALC001.LSP/Rule.txt");
    let r2 = base.join("regras/OUTRA.LSP/Rule.txt");
    let tela = base.join("Formulários SGI/interface/I070EMP/rule.txt");
    let relatorio = base.join("Modelos/M1.GER/regras/Cabecalho.SOnPrint.txt");
    for path in [&r1, &r2, &tela, &relatorio] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    }
    std::fs::write(
        &r1,
        "definir numero nTotal;\r\nfuncao CalculaIcms(Numero nBase); {\r\n    definir alfa aLocal;\r\n    Rotulo1:\r\n    nTotal = nBase;\r\n}\r\n",
    )
    .unwrap();
    std::fs::write(
        &r2,
        "Definir Funcao Dobro(Numero n);\nfuncao Dobro(Numero n); { n = n * 2; }\n",
    )
    .unwrap();
    std::fs::write(&tela, "definir numero nTelaTotal;\n").unwrap();
    std::fs::write(&relatorio, "definir numero nRelTotal;\n").unwrap();
    // Fora das regras, o arquivo e o JSON não entram.
    std::fs::write(base.join("regras/LEIAME.txt"), "definir numero nLeiame;\n").unwrap();
    std::fs::write(
        base.join("regras/M.json"),
        "{ \"definir numero nJson;\": 1 }",
    )
    .unwrap();
    let folder = crate::form::uri_from_path(&base);
    let r1_uri = crate::form::uri_from_path(&r1);

    // Com a análise da pasta desligada, a primeira busca lê o disco.
    let options = json!({ "workspaceFolders": [{ "uri": folder, "name": "x" }] });
    let (mut editor, _) = Editor::start_with(None, options);
    let found = workspace_symbols(&mut editor, "total");
    let names: Vec<_> = found.iter().map(|s| s.0.as_str()).collect();
    assert_eq!(names, ["nTotal", "nRelTotal", "nTelaTotal"], "{found:?}");
    assert_eq!(found[0], ("nTotal".into(), K::VARIABLE, "CALC001".into()));
    assert_eq!(found[1].2, "Cabecalho.SOnPrint");
    assert_eq!(found[2].2, "I070EMP");

    // Funções, declaração e implementação, variável de dentro da função e rótulo.
    assert_eq!(
        workspace_symbols(&mut editor, "dobro"),
        [
            ("Dobro".into(), K::FUNCTION, "OUTRA".into()),
            ("Dobro".into(), K::FUNCTION, "OUTRA".into())
        ]
    );
    assert_eq!(workspace_symbols(&mut editor, "alocal").len(), 1);
    assert_eq!(
        workspace_symbols(&mut editor, "rotulo1"),
        [("Rotulo1".into(), K::KEY, "CALC001".into())]
    );
    // Subsequência, sem diferenciar caixa, e o parâmetro não entra.
    assert_eq!(workspace_symbols(&mut editor, "clcicm")[0].0, "CalculaIcms");
    assert!(workspace_symbols(&mut editor, "nbase").is_empty());
    assert!(workspace_symbols(&mut editor, "nleiame").is_empty());
    assert!(workspace_symbols(&mut editor, "njson").is_empty());
    // A posição do nome.
    let response = editor.request("workspace/symbol", json!({ "query": "calculaicms" }));
    let symbols: Vec<lsp_types::SymbolInformation> =
        serde_json::from_value(response.response_result.unwrap()).unwrap();
    assert_eq!(symbols[0].location.uri.as_str(), r1_uri);
    assert_eq!(
        symbols[0].location.range,
        lsp_types::Range::new(
            lsp_types::Position::new(1, 7),
            lsp_types::Position::new(1, 18)
        )
    );

    // Arquivo alterado, criado e apagado no disco.
    std::fs::write(&r2, "definir numero nNovaTotal;\n").unwrap();
    let nova = base.join("regras/NOVA.LSP/Rule.txt");
    std::fs::create_dir_all(nova.parent().unwrap()).unwrap();
    std::fs::write(&nova, "definir numero nOutraTotal;\n").unwrap();
    std::fs::remove_file(&tela).unwrap();
    editor.notify(
        lsp_types::notification::DidChangeWatchedFiles::METHOD,
        json!({ "changes": [
            { "uri": crate::form::uri_from_path(&r2), "type": 2 },
            { "uri": crate::form::uri_from_path(&nova), "type": 1 },
            { "uri": crate::form::uri_from_path(&tela), "type": 3 },
        ] }),
    );
    let names: Vec<_> = workspace_symbols(&mut editor, "total")
        .into_iter()
        .map(|s| s.0)
        .collect();
    assert_eq!(names, ["nTotal", "nRelTotal", "nNovaTotal", "nOutraTotal"]);
    assert!(workspace_symbols(&mut editor, "dobro").is_empty());

    // O texto do editor vale no lugar do disco enquanto o arquivo está aberto.
    editor.open(&r1_uri, 1, "definir numero nSoNoEditor;\n");
    editor.diagnostics();
    assert_eq!(
        workspace_symbols(&mut editor, "nsoneditor"),
        [("nSoNoEditor".into(), K::VARIABLE, "CALC001".into())]
    );
    assert!(workspace_symbols(&mut editor, "calculaicms").is_empty());
    editor.close(&r1_uri);
    assert_eq!(workspace_symbols(&mut editor, "calculaicms").len(), 1);
    editor.stop();

    // Ligada a análise da pasta, o índice sai da leitura do início.
    let options =
        json!({ "analisar_pasta": true, "workspaceFolders": [{ "uri": folder, "name": "x" }] });
    let (mut editor, _) = Editor::start_with(None, options);
    let names: Vec<_> = workspace_symbols(&mut editor, "total")
        .into_iter()
        .map(|s| s.0)
        .collect();
    assert_eq!(names, ["nTotal", "nRelTotal", "nNovaTotal", "nOutraTotal"]);
    editor.stop();
    std::fs::remove_dir_all(&base).unwrap();
}

#[test]
fn busca_de_simbolos_limita_o_resultado() {
    let base = std::env::temp_dir().join(format!("senior-lsp-limite-{}", std::process::id()));
    let rule = base.join("regras/GRANDE.LSP/Rule.txt");
    std::fs::create_dir_all(rule.parent().unwrap()).unwrap();
    let text: String = (0..800)
        .map(|i| format!("definir numero nVar{i};\n"))
        .collect();
    std::fs::write(&rule, text).unwrap();
    let folder = crate::form::uri_from_path(&base);
    let (mut editor, _) = Editor::start_with(
        None,
        json!({ "workspaceFolders": [{ "uri": folder, "name": "x" }] }),
    );
    assert_eq!(workspace_symbols(&mut editor, "nvar").len(), 500);
    assert_eq!(workspace_symbols(&mut editor, "").len(), 500);
    // Os nomes mais curtos vêm primeiro.
    assert_eq!(workspace_symbols(&mut editor, "nvar1")[0].0, "nVar1");
    editor.stop();
    std::fs::remove_dir_all(&base).unwrap();
}

/// Código, linha inicial e texto do trecho de cada diagnóstico publicado.
fn found(params: &PublishDiagnosticsParams, text: &str) -> Vec<(String, u32, String)> {
    let lines: Vec<&str> = text.split('\n').collect();
    params
        .diagnostics
        .iter()
        .map(|d| {
            let Some(lsp_types::NumberOrString::String(code)) = &d.code else {
                unreachable!()
            };
            let line = lines[d.range.start.line as usize];
            let shown = if d.range.start.line == d.range.end.line {
                line[d.range.start.character as usize..d.range.end.character as usize].to_owned()
            } else {
                String::new()
            };
            (code.clone(), d.range.start.line, shown)
        })
        .collect()
}

fn severity_of(
    params: &PublishDiagnosticsParams,
    code: &str,
) -> Option<lsp_types::DiagnosticSeverity> {
    params
        .diagnostics
        .iter()
        .find(|d| d.code == Some(lsp_types::NumberOrString::String(code.into())))
        .and_then(|d| d.severity)
}

#[test]
fn diretiva_da_proxima_linha_esconde_o_diagnostico() {
    let (editor, _) = Editor::start(None);
    editor.open(RULE, 1, "Cancel;\nx = 1;");
    assert_eq!(codes(&editor.diagnostics()), ["SEN071"]);

    // A diretiva pula a linha vazia e o comentário entre ela e o código.
    let text = "Cancel;\n@ senior-lsp-disable-next-line SEN071 @\n\n/* outro\n   comentário */\nx = 1;\ny = 2;";
    editor.change(RULE, 2, text);
    assert!(editor.diagnostics().diagnostics.is_empty());

    // A diretiva de outra linha não esconde.
    let text = "@ senior-lsp-disable-next-line SEN071 @\nx = 1;\nCancel;\nx = 1;";
    editor.change(RULE, 3, text);
    let d = editor.diagnostics();
    assert_eq!(codes(&d), ["SEN071", "SEN073"]);
    editor.stop();
}

#[test]
fn diretiva_de_trecho_com_varios_codigos_e_enable() {
    let (editor, _) = Editor::start(None);
    let text = "@ senior-lsp-disable SEN060, sen071 @\nCancel;\nx = 2 e -3;\n@ senior-lsp-enable SEN060 @\ny = 2 e -3;";
    editor.open(RULE, 1, text);
    // O SEN060 volta depois do enable, e o SEN071 vale até o fim do arquivo.
    let d = editor.diagnostics();
    assert_eq!(found(&d, text), [("SEN060".to_owned(), 4, "-3".to_owned())]);
    editor.stop();
}

#[test]
fn diretiva_sem_enable_vale_ate_o_fim_do_arquivo() {
    let (editor, _) = Editor::start(None);
    let text = "x = 1;\n@ senior-lsp-disable SEN060 @\ny = 2 e -3;\nz = 2 e -3;";
    editor.open(RULE, 1, text);
    assert!(editor.diagnostics().diagnostics.is_empty());
    editor.stop();
}

#[test]
fn diretiva_mal_escrita_e_sem_efeito_viram_aviso() {
    let (editor, _) = Editor::start(None);
    let text = "@ senior-lsp-disable SEN999 @\n@ senior-lsp-enable SEN048 @\n@ senior-lsp-disable-next-line @\n@ senior-lsp-disable-next-line SEN071, SEN020 @\n@ senior-lsp-disable-next-line SEN048 @\nx = 1;";
    editor.open(RULE, 1, text);
    let d = editor.diagnostics();
    assert_eq!(
        found(&d, text),
        [
            ("SEN072".to_owned(), 0, "SEN999".to_owned()),
            ("SEN072".to_owned(), 1, "SEN048".to_owned()),
            (
                "SEN072".to_owned(),
                2,
                "senior-lsp-disable-next-line".to_owned()
            ),
            ("SEN073".to_owned(), 3, "SEN071".to_owned()),
            ("SEN072".to_owned(), 3, "SEN020".to_owned()),
            ("SEN073".to_owned(), 4, "SEN048".to_owned()),
        ]
    );
    // Na linha 3 o SEN020 é recusado e o SEN071 vale, mas não há o que esconder. Só os códigos
    // que não esconderam nada saem como diretiva sem efeito, e o editor os esmaece.
    let unused = d
        .diagnostics
        .iter()
        .filter(|d| d.code == Some(lsp_types::NumberOrString::String("SEN073".into())));
    for d in unused {
        assert_eq!(d.tags, Some(vec![lsp_types::DiagnosticTag::UNNECESSARY]));
    }
    editor.stop();
}

#[test]
fn comentario_de_bloco_e_aceito_e_o_erro_de_sintaxe_nao_se_esconde() {
    let (editor, _) = Editor::start(None);
    let text = "/* senior-lsp-disable-next-line SEN043 */\ndefinir alfa a;\na = 1;\n@ senior-lsp-disable-next-line SEN021 @\nb = ;";
    editor.open(RULE, 1, text);
    let d = editor.diagnostics();
    // O SEN043 está na linha 2, e a diretiva do bloco vale para a 1. A do erro de sintaxe é recusada.
    assert_eq!(
        found(&d, text)
            .into_iter()
            .map(|(c, l, _)| (c, l))
            .collect::<Vec<_>>(),
        [
            ("SEN021".to_owned(), 4),
            ("SEN043".to_owned(), 2),
            ("SEN073".to_owned(), 0),
            ("SEN072".to_owned(), 3),
        ]
    );
    let text = "definir alfa a;\n/* senior-lsp-disable-next-line\n   SEN043 */\na = 1;";
    editor.change(RULE, 2, text);
    assert!(editor.diagnostics().diagnostics.is_empty());
    editor.stop();
}

#[test]
fn diretiva_esconde_o_aviso_do_web_service() {
    let base = std::env::temp_dir().join(format!("senior-lsp-ws-ignora-{}", std::process::id()));
    let porta = base.join("Web Services/interno/com.empresa.vendas/Consultar");
    std::fs::create_dir_all(&porta).unwrap();
    std::fs::write(
        porta.join("Port.json"),
        "{\"params\":[{\"name\":\"CodEmp\",\"kind\":\"pkIn\",\"type\":\"ptInteger\"}]}",
    )
    .unwrap();
    let regra = base.join("regras/R1.LSP/Rule.txt");
    std::fs::create_dir_all(regra.parent().unwrap()).unwrap();
    let regra_uri = crate::form::uri_from_path(&regra);

    let (editor, _) = Editor::start(None);
    let text = "Definir interno.com.empresa.vendas.Consultar ws;\n\
                ws.CodRep = 2;\n\
                @ senior-lsp-disable-next-line SEN069 @\n\
                ws.CodOutro = 2;\n\
                ws.CodEmp = 2;";
    editor.open(&regra_uri, 1, text);
    let d = editor.diagnostics();
    assert_eq!(
        found(&d, text),
        [("SEN069".to_owned(), 1, "CodRep".to_owned())]
    );
    editor.stop();
    std::fs::remove_dir_all(&base).unwrap();
}

#[test]
fn diretiva_em_modelo_de_relatorio_e_em_regra_separada() {
    let base =
        std::env::temp_dir().join(format!("senior-lsp-ignora-modelo-{}", std::process::id()));
    let model = base.join("Modelos/M1.GER");
    let regras = model.join("regras");
    std::fs::create_dir_all(&regras).unwrap();
    let header = r#"{ "children": [ { "rule": { "prop_name": "SOnPrint", "lines": [
  "Definir Alfa aTxt;",
  "@ senior-lsp-disable-next-line SEN052 @",
  "Inexistente(1);",
  "Outra(2);"
] } } ] }"#;
    let header_path = model.join("Cabecalho.json");
    std::fs::write(&header_path, header).unwrap();
    let uri = crate::form::uri_from_path(&header_path);
    let separada = regras.join("Rodape.Campo.SOnPrint.txt");
    let texto = "@ senior-lsp-disable-next-line SEN052 @\r\nInexistente(1);\r\nOutra(2);\r\n";
    std::fs::write(&separada, texto).unwrap();
    let separada_uri = crate::form::uri_from_path(&separada);
    std::fs::write(
        model.join("Rodape.json"),
        r#"{ "children": [ { "name": "Campo", "rule": { "prop_name": "SOnPrint", "lines": "regras/Rodape.Campo.SOnPrint.txt" } } ] }"#,
    )
    .unwrap();

    let (editor, _) = Editor::start(None);
    editor.open(&uri, 1, header);
    // A linha da diretiva e a do código, no JSON, não contam: só a segunda chamada aparece.
    let d = editor.diagnostics();
    let lines: Vec<_> = d
        .diagnostics
        .iter()
        .map(|d| (d.code.clone().unwrap(), d.range.start.line))
        .collect();
    assert_eq!(
        lines,
        [(lsp_types::NumberOrString::String("SEN052".into()), 4)]
    );
    editor.open(&separada_uri, 1, texto);
    let d = editor.diagnostics();
    assert_eq!(codes(&d), ["SEN052"]);
    assert_eq!(d.diagnostics[0].range.start.line, 2);
    editor.stop();
    std::fs::remove_dir_all(&base).unwrap();
}

/// Cria `senior-lsp.json` e uma regra comum numa pasta de teste. Devolve a pasta, o arquivo de
/// configuração e o URI da regra.
fn pasta_com_config(
    name: &str,
    config: &str,
    rule: &str,
    text: &str,
) -> (std::path::PathBuf, std::path::PathBuf, String) {
    let base = std::env::temp_dir().join(format!("senior-lsp-{name}-{}", std::process::id()));
    let regra = base.join(rule);
    std::fs::create_dir_all(regra.parent().unwrap()).unwrap();
    std::fs::write(&regra, text).unwrap();
    let config_path = base.join("senior-lsp.json");
    std::fs::write(&config_path, config).unwrap();
    (base, config_path, crate::form::uri_from_path(&regra))
}

fn config_mudou(editor: &Editor, config: &std::path::Path) {
    editor.notify(
        lsp_types::notification::DidChangeWatchedFiles::METHOD,
        json!({ "changes": [{ "uri": crate::form::uri_from_path(config), "type": 2 }] }),
    );
}

#[test]
fn configuracao_muda_o_nivel_com_override_e_recarrega() {
    let (base, config, uri) = pasta_com_config(
        "config",
        r#"{ "diagnostics": { "SEN060": "error", "SEN071": "off" },
              "overrides": [ { "files": "Modelos/**", "diagnostics": { "SEN060": "hint" } },
                             { "files": ["Modelos/**/*.txt"], "diagnostics": { "SEN060": "off" } } ] }"#,
        "regras/R1.LSP/Rule.txt",
        "",
    );
    let text = "Cancel;\nx = 2 e -3;";
    let modelo = base.join("Modelos/M1.LSP/Rule.txt");
    std::fs::create_dir_all(modelo.parent().unwrap()).unwrap();
    std::fs::write(&modelo, text).unwrap();
    let modelo_uri = crate::form::uri_from_path(&modelo);

    let (editor, _) = Editor::start(None);
    editor.open(&uri, 1, text);
    let d = editor.diagnostics();
    // O SEN071 está desligado e o SEN060 sobe para erro.
    assert_eq!(codes(&d), ["SEN060"]);
    assert_eq!(
        severity_of(&d, "SEN060"),
        Some(lsp_types::DiagnosticSeverity::ERROR)
    );

    // O último override que casa vence.
    editor.open(&modelo_uri, 1, text);
    assert!(editor.diagnostics().diagnostics.is_empty());

    // Com o arquivo alterado, os abertos são publicados de novo.
    std::fs::write(&config, r#"{ "diagnostics": { "SEN060": "info" } }"#).unwrap();
    config_mudou(&editor, &config);
    let mut by_uri = std::collections::HashMap::new();
    for _ in 0..2 {
        let d = editor.diagnostics();
        by_uri.insert(d.uri.to_string(), d);
    }
    assert_eq!(
        severity_of(&by_uri[&uri], "SEN060"),
        Some(lsp_types::DiagnosticSeverity::INFORMATION)
    );
    assert_eq!(codes(&by_uri[&uri]), ["SEN071", "SEN060"]);
    assert_eq!(codes(&by_uri[&modelo_uri]), ["SEN071", "SEN060"]);
    editor.stop();
    std::fs::remove_dir_all(&base).unwrap();
}

#[test]
fn configuracao_em_off_nao_torna_a_diretiva_sem_efeito() {
    let (base, _, uri) = pasta_com_config(
        "config-off",
        r#"{ "diagnostics": { "SEN071": "off" } }"#,
        "regras/R1.LSP/Rule.txt",
        "",
    );
    let (editor, _) = Editor::start(None);
    let text = "Cancel;\n@ senior-lsp-disable-next-line SEN071 @\nx = 1;";
    editor.open(&uri, 1, text);
    assert!(editor.diagnostics().diagnostics.is_empty());
    editor.stop();
    std::fs::remove_dir_all(&base).unwrap();
}

#[test]
fn configuracao_com_json_invalido_avisa_e_segue_sem_ela() {
    let (base, config, uri) = pasta_com_config(
        "config-ruim",
        r#"{ "diagnostics": { "SEN060": "off" } "#,
        "regras/R1.LSP/Rule.txt",
        "",
    );
    let (editor, _) = Editor::start(None);
    let text = "x = 2 e -3;";
    editor.open(&uri, 1, text);
    let message = editor.warning();
    assert!(message.contains("senior-lsp.json"), "{message}");
    assert!(message.contains("ignorado"), "{message}");
    // Sem a configuração, o aviso continua como o servidor o emite.
    let d = editor.diagnostics();
    assert_eq!(codes(&d), ["SEN060"]);
    assert_eq!(
        severity_of(&d, "SEN060"),
        Some(lsp_types::DiagnosticSeverity::WARNING)
    );

    // Abrir outro arquivo lê a configuração de novo, mas o mesmo aviso não se repete.
    let outro = uri.replace("R1.LSP", "R2.LSP");
    editor.open(&outro, 1, text);
    assert!(
        matches!(editor.recv(), Message::Notification(n) if n.method == PublishDiagnostics::METHOD)
    );

    // Corrigido o arquivo, o servidor volta a usá-lo, e o código desconhecido vira aviso.
    std::fs::write(
        &config,
        r#"{ "diagnostics": { "SEN060": "off", "SEN999": "off" } }"#,
    )
    .unwrap();
    config_mudou(&editor, &config);
    let message = editor.warning();
    assert!(message.contains("SEN999"), "{message}");
    assert!(editor.diagnostics().diagnostics.is_empty());
    editor.stop();
    std::fs::remove_dir_all(&base).unwrap();
}

#[test]
fn configuracao_vale_na_analise_da_pasta_e_limpa_o_que_ficou() {
    let (base, config, uri) = pasta_com_config(
        "config-pasta",
        r#"{ "diagnostics": { "SEN052": "off" } }"#,
        "regras/R1.LSP/Rule.txt",
        "NaoExiste();",
    );
    let folder = crate::form::uri_from_path(&base);
    let (editor, _) = Editor::start_with(
        None,
        json!({ "analisar_pasta": true, "workspaceFolders": [{ "uri": folder, "name": "x" }] }),
    );
    // O código está desligado, então a regra não tem o que publicar.
    editor.quiet();

    std::fs::write(&config, r#"{ "diagnostics": { "SEN052": "warning" } }"#).unwrap();
    config_mudou(&editor, &config);
    let d = editor.diagnostics();
    assert_eq!(d.uri.as_str(), uri);
    assert_eq!(
        severity_of(&d, "SEN052"),
        Some(lsp_types::DiagnosticSeverity::WARNING)
    );

    std::fs::write(&config, r#"{ "diagnostics": { "SEN052": "off" } }"#).unwrap();
    config_mudou(&editor, &config);
    let d = editor.diagnostics();
    assert_eq!(d.uri.as_str(), uri);
    assert!(d.diagnostics.is_empty());
    editor.stop();
    std::fs::remove_dir_all(&base).unwrap();
}

/// Títulos das ações "Ignorar" oferecidas na posição.
fn ignore_titles(editor: &mut Editor, line: u32, character: u32) -> Vec<String> {
    let response = editor.request(
        lsp_types::request::CodeActionRequest::METHOD,
        json!({ "textDocument": { "uri": RULE },
                "range": { "start": { "line": line, "character": character },
                           "end": { "line": line, "character": character } },
                "context": { "diagnostics": [] } }),
    );
    let actions: Vec<lsp_types::CodeActionOrCommand> =
        serde_json::from_value(response.response_result.unwrap()).unwrap();
    actions
        .into_iter()
        .filter_map(|a| match a {
            lsp_types::CodeActionOrCommand::CodeAction(a) if a.title.starts_with("Ignorar") => {
                Some(a.title)
            }
            _ => None,
        })
        .collect()
}

#[test]
fn correcao_rapida_insere_e_acrescenta_a_diretiva() {
    let (mut editor, _) = Editor::start(None);
    let text = "se (1 = 1) {\n    Cancel;\n    x = 2 e -3;\n}";
    editor.open(RULE, 1, text);
    editor.diagnostics();
    // O SEN071 começa na linha 2, e a diretiva entra acima, com a indentação dela.
    let fixed = apply_fix(&mut editor, text, 2, 4, "Ignorar SEN071");
    assert_eq!(
        fixed,
        "se (1 = 1) {\n    Cancel;\n    @ senior-lsp-disable-next-line SEN071 @\n    x = 2 e -3;\n}"
    );

    // Com a diretiva na linha de cima, o outro código entra nela.
    editor.change(RULE, 2, &fixed);
    let d = editor.diagnostics();
    assert_eq!(codes(&d), ["SEN060"]);
    let at = d.diagnostics[0].range.start;
    let again = apply_fix(&mut editor, &fixed, at.line, at.character, "Ignorar SEN060");
    assert_eq!(
        again,
        "se (1 = 1) {\n    Cancel;\n    @ senior-lsp-disable-next-line SEN071, SEN060 @\n    x = 2 e -3;\n}"
    );
    editor.change(RULE, 3, &again);
    assert!(editor.diagnostics().diagnostics.is_empty());
    editor.stop();
}

#[test]
fn correcao_rapida_so_para_o_que_se_pode_esconder() {
    let (mut editor, _) = Editor::start(None);
    // O SEN021 é erro de sintaxe, e o SEN073 é aviso sobre a própria diretiva.
    let text = "x = ;\n@ senior-lsp-disable-next-line SEN048 @\ny = 1;";
    editor.open(RULE, 1, text);
    editor.diagnostics();
    assert!(ignore_titles(&mut editor, 0, 4).is_empty());
    assert!(ignore_titles(&mut editor, 1, 35).is_empty());
    // Fora de qualquer diagnóstico, nada.
    assert!(ignore_titles(&mut editor, 2, 0).is_empty());
    editor.stop();
}

#[test]
fn correcao_rapida_oferece_uma_acao_por_codigo_e_respeita_crlf() {
    let (mut editor, _) = Editor::start(None);
    let text = "Cancel;\r\nx = 2 e -3;";
    editor.open(RULE, 1, text);
    editor.diagnostics();
    let mut titles = ignore_titles(&mut editor, 1, 8);
    titles.sort();
    assert_eq!(
        titles,
        ["Ignorar SEN060 nesta linha", "Ignorar SEN071 nesta linha"]
    );
    let fixed = apply_fix(&mut editor, text, 1, 8, "Ignorar SEN071");
    assert_eq!(
        fixed,
        "Cancel;\r\n@ senior-lsp-disable-next-line SEN071 @\r\nx = 2 e -3;"
    );
    editor.stop();
}

/// Pede a ação "Extrair função" para o trecho e devolve o texto depois de aplicar as edições, ou
/// `None` se o servidor não oferece a ação.
fn extract_in(uri: &str, text: &str, from: (u32, u32), to: (u32, u32)) -> Option<String> {
    let (mut editor, _) = Editor::start(None);
    editor.open(uri, 1, text);
    editor.diagnostics();
    let response = editor.request(
        lsp_types::request::CodeActionRequest::METHOD,
        json!({ "textDocument": { "uri": uri },
                "range": { "start": { "line": from.0, "character": from.1 },
                           "end": { "line": to.0, "character": to.1 } },
                "context": { "diagnostics": [] } }),
    );
    let actions: Vec<lsp_types::CodeActionOrCommand> =
        serde_json::from_value(response.response_result.unwrap()).unwrap();
    editor.stop();
    let action = actions.into_iter().find_map(|a| match a {
        lsp_types::CodeActionOrCommand::CodeAction(a)
            if a.kind == Some(lsp_types::CodeActionKind::REFACTOR_EXTRACT) =>
        {
            Some(a)
        }
        _ => None,
    })?;
    assert_eq!(action.title, "Extrair função");
    let edits = action.edit.unwrap().changes.unwrap()[&uri.parse::<Uri>().unwrap()].clone();
    let offset = |p: lsp_types::Position| {
        text.split_inclusive('\n')
            .take(p.line as usize)
            .map(str::len)
            .sum::<usize>()
            + p.character as usize
    };
    // As edições valem sobre o texto original. Na mesma posição, a que vem antes na lista fica
    // antes no texto.
    let mut order: Vec<_> = edits.iter().enumerate().collect();
    order.sort_by_key(|(i, e)| std::cmp::Reverse((offset(e.range.start), *i)));
    let mut out = text.to_owned();
    for (_, e) in order {
        out.replace_range(offset(e.range.start)..offset(e.range.end), &e.new_text);
    }
    Some(out)
}

/// Seleciona as linhas de `first` a `last` (a partir de 0), do começo da primeira ao fim da
/// última.
fn extract_lines(text: &str, first: u32, last: u32) -> Option<String> {
    let end = text.lines().nth(last as usize).unwrap().chars().count() as u32;
    extract_in(RULE, text, (first, 0), (last, end))
}

const EXTRACT_EXAMPLE: &str = "definir alfa aMsg;\n\
                               definir numero nTotal;\n\
                               \n\
                               nTotal = nQtdPed * nPreUni;\n\
                               se (nTotal > 1000) {\n\
                               \x20   aMsg = \"Pedido acima do limite\";\n\
                               \x20   Mensagem(Retorna, aMsg);\n\
                               }\n\
                               GravarPedido();\n";

#[test]
fn extrair_funcao_leva_o_trecho_para_o_fim_do_arquivo() {
    assert_eq!(
        extract_lines(EXTRACT_EXAMPLE, 4, 7).unwrap(),
        "definir alfa aMsg;\n\
         definir numero nTotal;\n\
         definir funcao NovaFuncao();\n\
         \n\
         nTotal = nQtdPed * nPreUni;\n\
         NovaFuncao();\n\
         GravarPedido();\n\
         \n\
         funcao NovaFuncao(); {\n\
         \x20   se (nTotal > 1000) {\n\
         \x20       aMsg = \"Pedido acima do limite\";\n\
         \x20       Mensagem(Retorna, aMsg);\n\
         \x20   }\n\
         }\n"
    );
}

#[test]
fn extrair_funcao_aceita_a_selecao_com_espaco_e_comentario_nas_pontas() {
    let text = "definir numero n;\n@ antes @\n  n = 1;\n  n = 2;\n@ depois @\n";
    // Do fim da linha 0 ao começo da linha 5, pegando o comentário e as quebras.
    let out = extract_in(RULE, text, (0, 17), (4, 0)).unwrap();
    assert!(
        out.contains("\n@ antes @\n  NovaFuncao();\n@ depois @"),
        "{out}"
    );
    assert!(
        out.ends_with("funcao NovaFuncao(); {\n    n = 1;\n    n = 2;\n}\n"),
        "{out}"
    );
}

#[test]
fn extrair_funcao_escolhe_nome_livre() {
    let text = "definir funcao NovaFuncao();\n\
                definir numero n;\n\
                n = 1;\n\
                n = 2;\n\
                funcao NovaFuncao(); { n = 0; }\n";
    let out = extract_lines(text, 3, 3).unwrap();
    assert!(out.contains("\nNovaFuncao2();\n"), "{out}");
    assert!(out.contains("definir funcao NovaFuncao2();\n"), "{out}");
    assert!(
        out.ends_with("\nfuncao NovaFuncao2(); {\n    n = 2;\n}\n"),
        "{out}"
    );
    // Variável e função do ERP também ocupam o nome.
    let text = "definir numero NovaFuncao;\ndefinir numero NovaFuncao2;\nn = 1;\nn = 2;\n";
    let out = extract_lines(text, 3, 3).unwrap();
    assert!(out.contains("\nNovaFuncao3();\n"), "{out}");
}

#[test]
fn extrair_funcao_nao_repete_nome_de_outra_regra_do_formulario() {
    let base = std::env::temp_dir().join(format!("senior-lsp-extrair-{}", std::process::id()));
    let form = base.join("Formulários SGI/interface/F1");
    let action = form.join("actions/A1");
    std::fs::create_dir_all(&action).unwrap();
    std::fs::write(
        form.join("rule.txt"),
        "Definir Funcao NovaFuncao();\nfuncao NovaFuncao(); { }\n",
    )
    .unwrap();
    let rule = action.join("rule.txt");
    let text = "definir numero n;\nn = 1;\nn = 2;\n";
    std::fs::write(&rule, text).unwrap();
    let uri = crate::form::uri_from_path(&rule);
    let out = extract_in(&uri, text, (2, 0), (2, 6));
    std::fs::remove_dir_all(&base).unwrap();
    let out = out.unwrap();
    assert!(out.contains("\nNovaFuncao2();\n"), "{out}");
}

#[test]
fn extrair_funcao_respeita_crlf() {
    let text = EXTRACT_EXAMPLE.replace('\n', "\r\n");
    let out = extract_lines(&text, 4, 7).unwrap();
    assert_eq!(
        out.matches('\n').count(),
        out.matches("\r\n").count(),
        "{out:?}"
    );
    assert!(
        out.contains("definir funcao NovaFuncao();\r\n\r\nnTotal"),
        "{out:?}"
    );
    assert!(out.ends_with("\r\n\r\nfuncao NovaFuncao(); {\r\n    se (nTotal > 1000) {\r\n        aMsg = \"Pedido acima do limite\";\r\n        Mensagem(Retorna, aMsg);\r\n    }\r\n}\r\n"), "{out:?}");
}

#[test]
fn extrair_funcao_sem_quebra_no_fim_do_arquivo() {
    let text = "definir numero n;\nn = 1;\nn = 2;";
    let out = extract_lines(text, 1, 2).unwrap();
    assert_eq!(
        out,
        "definir numero n;\ndefinir funcao NovaFuncao();\nNovaFuncao();\n\nfuncao NovaFuncao(); {\n    n = 1;\n    n = 2;\n}\n"
    );
}

#[test]
fn extrair_funcao_sem_definir_poe_a_declaracao_no_comeco() {
    let text = "n = 1;\nse (n > 0) {\n    n = 2;\n}\n";
    let out = extract_lines(text, 2, 2).unwrap();
    assert_eq!(
        out,
        "Definir Funcao NovaFuncao();\nn = 1;\nse (n > 0) {\n    NovaFuncao();\n}\n\nFuncao NovaFuncao(); {\n    n = 2;\n}\n"
    );
}

#[test]
fn extrair_funcao_de_dentro_de_se_aninhado_mantem_a_indentacao_da_chamada() {
    let text = "definir numero n;\n\
                se (n > 0) {\n\
                \x20   enquanto (n > 1) {\n\
                \x20       n = n - 1;\n\
                \x20       se (n = 5) {\n\
                \x20           n = 4;\n\
                \x20       }\n\
                \x20   }\n\
                }\n";
    let out = extract_lines(text, 3, 6).unwrap();
    assert_eq!(
        out,
        "definir numero n;\n\
         definir funcao NovaFuncao();\n\
         se (n > 0) {\n\
         \x20   enquanto (n > 1) {\n\
         \x20       NovaFuncao();\n\
         \x20   }\n\
         }\n\
         \n\
         funcao NovaFuncao(); {\n\
         \x20   n = n - 1;\n\
         \x20   se (n = 5) {\n\
         \x20       n = 4;\n\
         \x20   }\n\
         }\n"
    );
}

#[test]
fn extrair_funcao_com_funcao_no_arquivo_poe_a_nova_no_fim() {
    let text = "definir numero n;\n\
                definir funcao Soma(Numero a);\n\
                definir alfa aTxt;\n\
                n = 1;\n\
                Soma(n);\n\
                funcao Soma(Numero a); {\n\
                \x20   a = a + 1;\n\
                }\n";
    let out = extract_lines(text, 3, 3).unwrap();
    assert_eq!(
        out,
        "definir numero n;\n\
         definir funcao Soma(Numero a);\n\
         definir funcao NovaFuncao();\n\
         definir alfa aTxt;\n\
         NovaFuncao();\n\
         Soma(n);\n\
         funcao Soma(Numero a); {\n\
         \x20   a = a + 1;\n\
         }\n\
         \n\
         funcao NovaFuncao(); {\n\
         \x20   n = 1;\n\
         }\n"
    );
}

#[test]
fn extrair_funcao_de_dentro_de_funcao_que_usa_so_globais() {
    let text = "definir numero n;\n\
                definir funcao F(Numero p);\n\
                funcao F(Numero p); {\n\
                \x20   n = 1;\n\
                \x20   n = n + 2;\n\
                }\n";
    let out = extract_lines(text, 3, 4).unwrap();
    assert!(
        out.contains("funcao F(Numero p); {\n    NovaFuncao();\n}\n"),
        "{out}"
    );
    assert!(
        out.ends_with("\nfuncao NovaFuncao(); {\n    n = 1;\n    n = n + 2;\n}\n"),
        "{out}"
    );
}

#[test]
fn extrair_funcao_mantem_o_texto_entre_aspas_em_varias_linhas() {
    // A barra no fim da linha continua o texto na linha de baixo, e a indentação dela é conteúdo.
    let text = "definir alfa aSql;\n\
                aSql = \"SELECT *\\\n\
                \x20  FROM E070EMP  \\\n\
                \x20 WHERE 1 = 1\";\n\
                aSql = aSql;\n";
    let out = extract_lines(text, 1, 4).unwrap();
    assert!(
        out.ends_with(
            "funcao NovaFuncao(); {\n    aSql = \"SELECT *\\\n   FROM E070EMP  \\\n  WHERE 1 = 1\";\n    aSql = aSql;\n}\n"
        ),
        "{out:?}"
    );
}

#[test]
fn extrair_funcao_em_regra_de_tela_e_de_relatorio() {
    let text = "definir numero n;\nn = 1;\nn = 2;\n";
    for uri in [
        "file:///x/Formul%C3%A1rios%20SGI/F1/rule.txt",
        "file:///x/Modelos/M1.GER/regras/Cabecalho.SOnPrint.txt",
    ] {
        let out = extract_in(uri, text, (2, 0), (2, 6)).unwrap();
        assert!(out.contains("\nNovaFuncao();\n"), "{uri}: {out}");
    }
}

#[test]
fn extrair_funcao_recusa_selecao_vazia_ou_que_corta_comando() {
    let text = "definir numero n;\nse (n = 1) {\n    n = 2;\n    n = 3;\n}\nn = 4;\n";
    assert_eq!(extract_in(RULE, text, (2, 4), (2, 4)), None, "vazia");
    assert_eq!(extract_in(RULE, text, (2, 0), (2, 4)), None, "só espaço");
    assert_eq!(
        extract_in(RULE, text, (2, 4), (2, 9)),
        None,
        "falta o ponto e vírgula"
    );
    assert_eq!(
        extract_in(RULE, text, (2, 6), (3, 10)),
        None,
        "começo cortado"
    );
    assert_eq!(
        extract_in(RULE, text, (1, 0), (2, 10)),
        None,
        "se pela metade"
    );
    assert_eq!(
        extract_in(RULE, text, (2, 4), (4, 1)),
        None,
        "termina depois do bloco"
    );
    assert_eq!(
        extract_in(RULE, text, (3, 4), (5, 6)),
        None,
        "blocos diferentes"
    );
    assert_eq!(extract_in(RULE, text, (1, 4), (1, 11)), None, "condição");
    assert!(
        extract_in(RULE, text, (1, 0), (4, 1)).is_some(),
        "o se inteiro"
    );
    assert!(
        extract_in(RULE, text, (2, 0), (3, 10)).is_some(),
        "dois comandos"
    );
    assert!(
        extract_in(RULE, text, (2, 4), (2, 10)).is_some(),
        "um comando"
    );
}

#[test]
fn extrair_funcao_recusa_trecho_com_definir_ou_funcao() {
    let text = "definir numero n;\n\
                se (n = 1) {\n\
                \x20   definir alfa aLocal;\n\
                \x20   aLocal = \"x\";\n\
                }\n\
                definir alfa aOutra;\n\
                definir funcao F();\n\
                n = 5;\n\
                funcao F(); { n = 1; }\n";
    assert!(extract_lines(text, 7, 7).is_some(), "controle");
    assert_eq!(extract_lines(text, 1, 4), None, "definir dentro do se");
    assert_eq!(extract_lines(text, 2, 3), None, "definir e uso");
    assert_eq!(extract_lines(text, 5, 5), None, "definir");
    assert_eq!(extract_lines(text, 6, 7), None, "definir funcao e comando");
    assert_eq!(extract_lines(text, 7, 8), None, "comando e funcao");
    assert_eq!(extract_lines(text, 8, 8), None, "funcao");
}

#[test]
fn extrair_funcao_recusa_pare_e_continue_sem_o_laco() {
    let text = "definir numero n;\n\
                enquanto (n < 9) {\n\
                \x20   n++;\n\
                \x20   se (n = 3) {\n\
                \x20       continue;\n\
                \x20   }\n\
                \x20   n++;\n\
                \x20   pare;\n\
                }\n\
                para (n = 0; n < 3; n++) {\n\
                \x20   se (n = 1) { pare; }\n\
                }\n";
    assert_eq!(extract_lines(text, 4, 4), None, "continue");
    assert_eq!(extract_lines(text, 7, 7), None, "pare");
    assert_eq!(extract_lines(text, 3, 5), None, "se com continue");
    assert_eq!(extract_lines(text, 6, 7), None, "comando e pare");
    assert!(extract_lines(text, 1, 8).is_some(), "o laço inteiro");
    assert!(extract_lines(text, 9, 11).is_some(), "o para inteiro");
    assert!(
        extract_lines(text, 10, 10).is_none(),
        "pare do para, sem o para"
    );
    assert!(extract_lines(text, 2, 2).is_some(), "sem pare");
}

#[test]
fn extrair_funcao_recusa_vapara_e_rotulo_que_cruzam_o_trecho() {
    let text = "definir numero n;\n\
                n = 1;\n\
                vapara fim;\n\
                n = 2;\n\
                ini:\n\
                n = 3;\n\
                vapara ini;\n\
                fim:\n\
                n = 4;\n\
                vapara outro;\n\
                outro:\n";
    assert_eq!(extract_lines(text, 2, 3), None, "vapara para fora");
    assert_eq!(extract_lines(text, 4, 5), None, "rótulo alvo de fora");
    assert_eq!(extract_lines(text, 6, 6), None, "vapara para rótulo fora");
    assert_eq!(
        extract_lines(text, 7, 8),
        None,
        "rótulo alvo de vapara de fora"
    );
    assert!(
        extract_lines(text, 4, 6).is_some(),
        "rótulo e vapara dentro"
    );
    assert!(
        extract_lines(text, 9, 10).is_some(),
        "outro rótulo e vapara dentro"
    );
    assert!(extract_lines(text, 1, 1).is_some(), "sem rótulo");
}

#[test]
fn extrair_funcao_dentro_de_funcao_recusa_parametro_e_variavel_local() {
    let text = "definir numero g;\n\
                definir funcao F(Numero p);\n\
                funcao F(Numero p); {\n\
                \x20   definir numero loc;\n\
                \x20   g = 1;\n\
                \x20   g = p;\n\
                \x20   loc = 2;\n\
                \x20   IntParaAlfa(g, aTxt);\n\
                }\n\
                funcao G(); {\n\
                \x20   g = 5;\n\
                }\n";
    assert!(extract_lines(text, 4, 4).is_some(), "só global");
    assert!(extract_lines(text, 7, 7).is_some(), "chamada com global");
    assert_eq!(extract_lines(text, 5, 5), None, "parâmetro");
    assert_eq!(
        extract_lines(text, 6, 6),
        None,
        "variável definida na função"
    );
    assert_eq!(extract_lines(text, 4, 6), None, "global e local juntas");
    assert!(
        extract_lines(text, 10, 10).is_some(),
        "outra função só com global"
    );
}

#[test]
fn extrair_funcao_dentro_de_funcao_recusa_sql_com_parametro() {
    let text = "definir cursor cur;\n\
                definir funcao F(Numero nCod);\n\
                funcao F(Numero nCod); {\n\
                \x20   cur.SQL \"SELECT 1 FROM E070EMP WHERE CODEMP = :nCod\";\n\
                \x20   cur.SQL \"SELECT 1 FROM E070EMP WHERE CODEMP = 1\";\n\
                }\n";
    assert_eq!(extract_lines(text, 3, 3), None, "usa o parâmetro no SQL");
    assert!(extract_lines(text, 4, 4).is_some(), "SQL sem parâmetro");
}

#[test]
fn extrair_funcao_recusa_trecho_com_erro_de_sintaxe() {
    let text = "definir numero n;\nn = ;\nn = 2;\n";
    assert_eq!(extract_lines(text, 1, 2), None);
    assert!(extract_lines(text, 2, 2).is_some());
}

#[test]
fn extrair_funcao_recusa_declaracao_na_linha_do_trecho() {
    let text = "definir numero n; n = 1;\nn = 2;\n";
    assert_eq!(extract_in(RULE, text, (0, 18), (0, 24)), None);
    assert!(extract_lines(text, 1, 1).is_some());
}

#[test]
fn extrair_funcao_respeita_o_filtro_de_tipos_do_cliente() {
    let (mut editor, _) = Editor::start(None);
    editor.open(RULE, 1, "definir numero n;\nn = 1;\n");
    editor.diagnostics();
    let mut kinds = |only: serde_json::Value| -> Vec<String> {
        let response = editor.request(
            lsp_types::request::CodeActionRequest::METHOD,
            json!({ "textDocument": { "uri": RULE },
                    "range": { "start": { "line": 1, "character": 0 },
                               "end": { "line": 1, "character": 6 } },
                    "context": { "diagnostics": [], "only": only } }),
        );
        response
            .response_result
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|a| a["kind"].as_str().map(str::to_owned))
            .collect()
    };
    // O comando selecionado pode ir para uma função ou para dentro de um `se` ou `enquanto`.
    let all = ["refactor.extract", "refactor.rewrite", "refactor.rewrite"];
    assert_eq!(kinds(json!(["refactor"])), all);
    assert_eq!(kinds(json!(["refactor.extract"])), ["refactor.extract"]);
    assert_eq!(kinds(json!(["refactor.rewrite"])), all[1..]);
    assert!(kinds(json!(["refactor.inline"])).is_empty());
    assert!(kinds(json!(["quickfix"])).is_empty());
    assert_eq!(kinds(json!(null)), all);
    editor.stop();
}

/// Posição do começo e do fim da primeira ocorrência de `needle` em `text`, em linha e coluna.
fn span_of(text: &str, needle: &str) -> ((u32, u32), (u32, u32)) {
    let start = text
        .find(needle)
        .unwrap_or_else(|| panic!("sem {needle:?}"));
    let position = |offset: usize| {
        let before = &text[..offset];
        let line = before.matches('\n').count() as u32;
        let column = before.rsplit('\n').next().unwrap().chars().count() as u32;
        (line, column)
    };
    (position(start), position(start + needle.len()))
}

/// Texto depois da ação de código `title` oferecida para o trecho, ou `None` se ela não é
/// oferecida ali.
fn refactor(text: &str, from: (u32, u32), to: (u32, u32), title: &str) -> Option<String> {
    let (mut editor, _) = Editor::start(None);
    editor.open(RULE, 1, text);
    editor.diagnostics();
    let response = editor.request(
        lsp_types::request::CodeActionRequest::METHOD,
        json!({ "textDocument": { "uri": RULE },
                "range": { "start": { "line": from.0, "character": from.1 },
                           "end": { "line": to.0, "character": to.1 } },
                "context": { "diagnostics": [] } }),
    );
    let actions: Vec<lsp_types::CodeActionOrCommand> =
        serde_json::from_value(response.response_result.unwrap()).unwrap();
    editor.stop();
    let action = actions.into_iter().find_map(|a| match a {
        lsp_types::CodeActionOrCommand::CodeAction(a) if a.title == title => Some(a),
        _ => None,
    })?;
    let edits = action.edit.unwrap().changes.unwrap()[&uri(RULE)].clone();
    let offset = |p: lsp_types::Position| {
        text.split_inclusive('\n')
            .take(p.line as usize)
            .map(str::len)
            .sum::<usize>()
            + p.character as usize
    };
    // As edições valem sobre o texto original. Na mesma posição, a que vem antes na lista fica
    // antes no texto.
    let mut order: Vec<_> = edits.iter().enumerate().collect();
    order.sort_by_key(|(i, e)| std::cmp::Reverse((offset(e.range.start), *i)));
    let mut out = text.to_owned();
    for (_, e) in order {
        out.replace_range(offset(e.range.start)..offset(e.range.end), &e.new_text);
    }
    Some(out)
}

/// A ação com o cursor no começo de `needle`.
fn refactor_at(text: &str, needle: &str, title: &str) -> Option<String> {
    let (at, _) = span_of(text, needle);
    refactor(text, at, at, title)
}

/// A ação com `needle` selecionado.
fn refactor_selecting(text: &str, needle: &str, title: &str) -> Option<String> {
    let (from, to) = span_of(text, needle);
    refactor(text, from, to, title)
}

/// Códigos dos erros que o servidor aponta no texto. O resultado de uma refatoração sobre um
/// texto sem erro também não pode ter.
fn errors_in(text: &str) -> Vec<String> {
    let (editor, _) = Editor::start(None);
    editor.open(RULE, 1, text);
    let diagnostics = editor.diagnostics().diagnostics;
    editor.stop();
    diagnostics
        .into_iter()
        .filter(|d| d.severity == Some(lsp_types::DiagnosticSeverity::ERROR))
        .filter_map(|d| match d.code {
            Some(lsp_types::NumberOrString::String(code)) => Some(code),
            _ => None,
        })
        .collect()
}

const INVERT: &str = "Inverter o se";

#[test]
fn inverter_o_se_troca_a_comparacao_e_os_lados() {
    let text = "definir numero a; definir numero x;\n\
                se (a = 1) {\n    x = 1;\n} senao {\n    x = 2;\n}\n";
    let inverted = refactor_at(text, "se (a", INVERT).unwrap();
    assert_eq!(
        inverted,
        "definir numero a; definir numero x;\n\
         se (a <> 1) {\n    x = 2;\n} senao {\n    x = 1;\n}\n"
    );
    assert!(errors_in(&inverted).is_empty());
    // Inverter de novo volta ao texto de antes, com o cursor na condição.
    assert_eq!(refactor_at(&inverted, "a <> 1", INVERT).unwrap(), text);

    // Cada comparação tem a sua contrária, e os lados sem bloco também trocam.
    for (before, after) in [
        ("a < 1", "a >= 1"),
        ("a > 1", "a <= 1"),
        ("a <= 1", "a > 1"),
        ("a >= 1", "a < 1"),
        ("a <> 1", "a = 1"),
    ] {
        let text =
            format!("definir numero a; definir numero x;\nse ({before}) x = 1; senao x = 2;\n");
        assert_eq!(
            refactor_at(&text, "se (", INVERT).unwrap(),
            format!("definir numero a; definir numero x;\nse ({after}) x = 2; senao x = 1;\n")
        );
    }
}

#[test]
fn inverter_o_se_troca_e_por_ou() {
    let head = "definir numero a; definir numero b; definir numero c; definir numero x;\n";
    let invert = |condition: &str| {
        let text = format!("{head}se ({condition}) x = 1; senao x = 2;\n");
        let inverted = refactor_at(&text, "se (", INVERT)?;
        assert!(errors_in(&inverted).is_empty(), "{inverted}");
        let condition = inverted.lines().nth(1).unwrap();
        Some(condition["se (".len()..condition.find(") x =").unwrap()].to_owned())
    };
    assert_eq!(invert("(a = 1) e (b > 2)").unwrap(), "(a <> 1) ou (b <= 2)");
    assert_eq!(invert("(a = 1) OU (b > 2)").unwrap(), "(a <> 1) E (b <= 2)");
    // O `e` vale antes do `ou`, então o lado com `e` ganha parênteses quando vira `ou`.
    assert_eq!(
        invert("(a = 1) e (b = 2) ou (c = 3)").unwrap(),
        "((a <> 1) ou (b <> 2)) e (c <> 3)"
    );
    assert_eq!(
        invert("(a = 1) ou (b = 2) e (c = 3)").unwrap(),
        "(a <> 1) e ((b <> 2) ou (c <> 3))"
    );
    assert_eq!(
        invert("((a = 1) ou (b = 2)) e (c = 3)").unwrap(),
        "((a <> 1) e (b <> 2)) ou (c <> 3)"
    );
    // Variável sozinha e conta não têm contrária conhecida.
    assert_eq!(invert("a"), None);
    assert_eq!(invert("(a = 1) e b"), None);
    assert_eq!(invert("a + 1"), None);
    // Outro campo do cursor também não, e nem o `e` cujo lado não tem contrária.
    let cursor = "definir cursor cur; definir numero x;\nse (cur.Campo) x = 1; senao x = 2;\n";
    assert_eq!(refactor_at(cursor, "se (", INVERT), None);
    assert_eq!(invert("b e (a = 1)"), None);

    // O nome fica na caixa em que estava escrito.
    for (before, after) in [
        ("cur.Achou", "cur.NaoAchou"),
        ("cur.NaoAchou", "cur.Achou"),
        ("CUR.ACHOU", "CUR.NAOACHOU"),
        ("cur.naoachou", "cur.achou"),
    ] {
        let text = |condition: &str, a: u8, b: u8| {
            format!(
                "definir cursor cur; definir numero x;\nse ({condition}) x = {a}; senao x = {b};\n"
            )
        };
        assert_eq!(
            refactor_at(&text(before, 1, 2), "se (", INVERT).unwrap(),
            text(after, 2, 1)
        );
    }
}

#[test]
fn inverter_o_se_so_com_senao_simples_e_no_cabecalho() {
    let head = "definir numero a; definir numero x;\n";
    let offered =
        |body: &str, needle: &str| refactor_at(&format!("{head}{body}"), needle, INVERT).is_some();
    // Sem `senao` não há lado para trocar.
    assert!(!offered("se (a = 1) x = 1;\n", "se ("));
    // O `se` do `senao` iria para logo depois da condição e pegaria o `senao` de fora.
    assert!(!offered(
        "se (a = 1) x = 1; senao se (a = 2) x = 2;\n",
        "se (a = 1"
    ));
    assert!(!offered(
        "se (a = 1) x = 1; senao enquanto (a < 3) se (a = 2) x = 2;\n",
        "se (a = 1"
    ));
    // Dentro de um bloco o `se` de dentro não escapa.
    let nested = "se (a = 1) x = 1; senao { se (a = 2) x = 2; }\n";
    assert!(offered(nested, "se (a = 1"));
    assert!(
        errors_in(&refactor_at(&format!("{head}{nested}"), "se (a = 1", INVERT).unwrap())
            .is_empty()
    );
    // O cursor nos comandos de dentro não oferece a ação do `se` de fora.
    let body = "se (a = 1) {\n    x = 1;\n} senao {\n    x = 2;\n}\n";
    assert!(offered(body, "(a = 1"));
    assert!(!offered(body, "x = 1"));
    assert!(!offered(body, "senao"));
    // Com erro de sintaxe no `se`, nada.
    assert!(!offered("se (a = ) x = 1; senao x = 2;\n", "se ("));
}

#[test]
fn trocar_chaves_por_inicio_e_fim_e_de_volta() {
    let braces = "definir numero a; definir numero x;\n\
                  se (a = 1) {\n    x = 1;\n}\n";
    let words = "definir numero a; definir numero x;\n\
                 se (a = 1) inicio\n    x = 1;\nfim\n";
    let to_words = "Trocar chaves por Inicio e Fim";
    let to_braces = "Trocar Inicio e Fim por chaves";
    // A caixa das palavras segue a do primeiro `definir` do arquivo.
    assert_eq!(refactor_at(braces, "{", to_words).unwrap(), words);
    assert_eq!(refactor_at(braces, "}", to_words).unwrap(), words);
    assert_eq!(refactor_at(words, "inicio", to_braces).unwrap(), braces);
    assert_eq!(refactor_at(words, "fim", to_braces).unwrap(), braces);
    assert!(errors_in(words).is_empty());
    // Cada bloco só oferece a troca para a outra forma, e só nas pontas dele.
    assert_eq!(refactor_at(braces, "{", to_braces), None);
    assert_eq!(refactor_at(braces, "x = 1", to_words), None);
    assert_eq!(refactor_at(braces, "se (", to_words), None);

    // A palavra não pode colar no que vem depois, e com o arquivo em maiúsculas ela também vai.
    let glued = "DEFINIR NUMERO a; DEFINIR NUMERO x;\nSE (a = 1) {x = 1;}\nSE (a = 2) {}\n";
    let first = refactor_at(glued, "{x", to_words).unwrap();
    assert_eq!(
        first,
        "DEFINIR NUMERO a; DEFINIR NUMERO x;\nSE (a = 1) INICIO x = 1;FIM\nSE (a = 2) {}\n"
    );
    let second = refactor_at(&first, "{}", to_words).unwrap();
    assert_eq!(
        second,
        "DEFINIR NUMERO a; DEFINIR NUMERO x;\nSE (a = 1) INICIO x = 1;FIM\nSE (a = 2) INICIO FIM\n"
    );
    assert!(errors_in(&second).is_empty());

    // Com blocos um dentro do outro, troca o da ponta que está no cursor, e o `;` depois do fim
    // fica onde está.
    let nested = "Definir Numero a; Definir Numero x;\n\
                  Se (a = 1) {\n    Se (a = 2) {\n        x = 1;\n    };\n}\n";
    assert_eq!(
        refactor_at(nested, "};", to_words).unwrap(),
        "Definir Numero a; Definir Numero x;\n\
         Se (a = 1) {\n    Se (a = 2) Inicio\n        x = 1;\n    Fim;\n}\n"
    );
}

#[test]
fn envolver_os_comandos_com_se_e_com_enquanto() {
    let text = "definir numero a; definir numero x;\n\
                enquanto (a < 3) {\n\
                \x20   x = 1;\n\
                \x20   a = a + 1;\n\
                \x20   pare;\n\
                }\n";
    let lines = |first: usize, last: usize, title: &str| {
        let end = text.lines().nth(last).unwrap().chars().count() as u32;
        refactor(text, (first as u32, 0), (last as u32, end), title)
    };
    let wrapped = lines(2, 3, "Envolver com Se").unwrap();
    assert_eq!(
        wrapped,
        "definir numero a; definir numero x;\n\
         enquanto (a < 3) {\n\
         \x20   se () {\n\
         \x20       x = 1;\n\
         \x20       a = a + 1;\n\
         \x20   }\n\
         \x20   pare;\n\
         }\n"
    );
    // A condição vazia do `se` é erro, de propósito, para ser preenchida.
    assert_eq!(errors_in(&wrapped), ["SEN021"]);
    let looped = lines(2, 3, "Envolver com Enquanto").unwrap();
    assert!(looped.contains("    enquanto () {\n        x = 1;\n"));

    // O `pare` do laço de fora passaria a valer para o laço novo.
    assert!(lines(2, 4, "Envolver com Se").is_some());
    assert_eq!(lines(2, 4, "Envolver com Enquanto"), None);
    // O laço inteiro leva o `pare` junto.
    assert!(lines(1, 5, "Envolver com Enquanto").is_some());
    // A seleção que corta um comando não vale, nem a vazia.
    assert_eq!(refactor(text, (2, 4), (2, 8), "Envolver com Se"), None);
    assert_eq!(refactor(text, (2, 4), (2, 4), "Envolver com Se"), None);

    // Quebra de linha do Windows e palavras em maiúscula quando o arquivo usa assim.
    let crlf = "Definir Numero x;\r\nx = 1;\r\n";
    assert_eq!(
        refactor(crlf, (1, 0), (1, 6), "Envolver com Se").unwrap(),
        "Definir Numero x;\r\nSe () {\r\n    x = 1;\r\n}\r\n"
    );
    // Rótulo que um `vapara` de fora alcança não vai para dentro do bloco.
    let label = "definir numero x;\nvapara fim;\nx = 1;\nfim:\nx = 2;\n";
    assert_eq!(refactor(label, (3, 0), (4, 6), "Envolver com Se"), None);
    assert!(refactor(label, (2, 0), (2, 6), "Envolver com Se").is_some());
}

const EXTRACT_VARIABLE: &str = "Extrair variável";

#[test]
fn extrair_variavel_de_conta_e_de_texto() {
    let text = "definir numero nQtd; definir numero nPre; definir numero nTotal;\n\
                definir alfa aNum; definir alfa aMsg;\n\
                \n\
                se (nQtd > 0) {\n\
                \x20   nTotal = nQtd * nPre + 10;\n\
                \x20   aMsg = \"Pedido \" + aNum + \" ok\";\n\
                }\n";
    let number = refactor_selecting(text, "nQtd * nPre", EXTRACT_VARIABLE).unwrap();
    assert_eq!(
        number,
        "definir numero nQtd; definir numero nPre; definir numero nTotal;\n\
         definir alfa aNum; definir alfa aMsg;\n\
         definir numero nNovaVariavel;\n\
         \n\
         se (nQtd > 0) {\n\
         \x20   nNovaVariavel = nQtd * nPre;\n\
         \x20   nTotal = nNovaVariavel + 10;\n\
         \x20   aMsg = \"Pedido \" + aNum + \" ok\";\n\
         }\n"
    );
    assert!(errors_in(&number).is_empty());
    let alfa = refactor_selecting(text, "\"Pedido \" + aNum", EXTRACT_VARIABLE).unwrap();
    assert!(alfa.contains("definir alfa aMsg;\ndefinir alfa aNovaVariavel;\n"));
    assert!(alfa.contains(
        "    aNovaVariavel = \"Pedido \" + aNum;\n    aMsg = aNovaVariavel + \" ok\";\n"
    ));
    assert!(errors_in(&alfa).is_empty());

    // Número, texto, conta entre parênteses e conta com sinal também podem sair.
    for (selected, kind) in [("10", "numero n"), ("\" ok\"", "alfa a")] {
        let out = refactor_selecting(text, selected, EXTRACT_VARIABLE).unwrap();
        assert!(
            out.contains(&format!("definir {kind}NovaVariavel;")),
            "{out}"
        );
        assert!(errors_in(&out).is_empty(), "{out}");
    }
    let signs = "definir numero a; definir numero b; definir numero x;\nx = a * (b + 1) - -b;\n";
    for selected in ["(b + 1)", "-b", "a * (b + 1)"] {
        let out = refactor_selecting(signs, selected, EXTRACT_VARIABLE).unwrap();
        assert!(
            out.contains(&format!("nNovaVariavel = {selected};\n")),
            "{out}"
        );
        assert!(errors_in(&out).is_empty(), "{out}");
    }

    // A conta da condição do `se` sai para antes dele, e o nome novo não repete um que existe.
    let condition = "definir numero nLim; definir numero nNovaVariavel;\nse (nNovaVariavel > nLim * 2) nLim = 0;\n";
    assert_eq!(
        refactor_selecting(condition, "nLim * 2", EXTRACT_VARIABLE).unwrap(),
        "definir numero nLim; definir numero nNovaVariavel;\n\
         definir numero nNovaVariavel2;\n\
         nNovaVariavel2 = nLim * 2;\n\
         se (nNovaVariavel > nNovaVariavel2) nLim = 0;\n"
    );
}

#[test]
fn extrair_variavel_so_onde_o_resultado_e_o_mesmo() {
    let head = "definir numero a; definir numero b; definir numero x;\n\
                definir alfa t; definir cursor cur;\n";
    let offered = |body: &str, selected: &str| {
        refactor_selecting(&format!("{head}{body}"), selected, EXTRACT_VARIABLE).is_some()
    };
    assert!(offered("x = a * 2 + b;\n", "a * 2"));
    // `2 + b` não é uma parte da conta, que é feita da esquerda para a direita.
    assert!(!offered("x = a * 2 + b;\n", "2 + b"));
    // Nome sozinho não ganha nada indo para outra variável.
    assert!(!offered("x = a * 2 + b;\n", "b"));
    // Comparação e `e` não podem ir sozinhos numa atribuição.
    assert!(!offered("se (a > b + 1) x = 1;\n", "a > b + 1"));
    assert!(offered("se (a > b + 1) x = 1;\n", "b + 1"));
    assert!(!offered(
        "se ((a > 1) e (b > 1)) x = 1;\n",
        "(a > 1) e (b > 1)"
    ));
    // A condição do laço é refeita a cada volta.
    assert!(!offered("enquanto (a < b * 2) a = a + 1;\n", "b * 2"));
    assert!(!offered(
        "para (a = 1; a < b * 2; a = a + 1) x = 1;\n",
        "b * 2"
    ));
    // O comando sem bloco de um `se` não tem linha de cima no mesmo lugar, e o do `senao se`
    // também não.
    assert!(!offered("se (a > 1) x = b * 2;\n", "b * 2"));
    assert!(offered("se (a > 1) { x = b * 2; }\n", "b * 2"));
    assert!(!offered(
        "se (a > 1) x = 1; senao se (a > b * 2) x = 2;\n",
        "b * 2"
    ));
    // Nome sem `definir` numa regra comum não tem tipo conhecido.
    assert!(!offered("x = nSemDefinir * 2;\n", "nSemDefinir * 2"));
    // Texto com número não é atribuição válida, e parênteses em texto também não.
    assert!(!offered("x = a + t;\n", "a + t"));
    // O texto do SQL do cursor é conferido como SQL, e numa variável não seria.
    assert!(!offered(
        "cur.SQL \"SELECT CodEmp FROM E070EMP\";\n",
        "\"SELECT CodEmp FROM E070EMP\""
    ));
    // Argumento de chamada pode sair.
    assert!(offered("IntParaAlfa(a * 2, t);\n", "a * 2"));
    // Seleção vazia ou só de espaço.
    assert_eq!(
        refactor(
            &format!("{head}x = a * 2;\n"),
            (2, 4),
            (2, 4),
            EXTRACT_VARIABLE
        ),
        None
    );
}

const INLINE: &str = "Embutir função";

#[test]
fn embutir_funcao_poe_os_comandos_no_lugar_da_chamada() {
    let text = "definir funcao Soma();\n\
                definir numero x; definir numero y;\n\
                se (x = 1) {\n\
                \x20   Soma();\n\
                }\n\
                \n\
                funcao Soma(); {\n\
                \x20   @ soma os dois @\n\
                \x20   x = x + 1;\n\
                \x20   se (x > 2) {\n\
                \x20       y = x;\n\
                \x20   }\n\
                }\n";
    let inlined = refactor_at(text, "Soma();\n}", INLINE).unwrap();
    assert_eq!(
        inlined,
        "definir funcao Soma();\n\
         definir numero x; definir numero y;\n\
         se (x = 1) {\n\
         \x20   @ soma os dois @\n\
         \x20   x = x + 1;\n\
         \x20   se (x > 2) {\n\
         \x20       y = x;\n\
         \x20   }\n\
         }\n\
         \n\
         funcao Soma(); {\n\
         \x20   @ soma os dois @\n\
         \x20   x = x + 1;\n\
         \x20   se (x > 2) {\n\
         \x20       y = x;\n\
         \x20   }\n\
         }\n"
    );
    assert!(errors_in(&inlined).is_empty());
    // O cursor tem que estar no nome da chamada, e a declaração não é chamada.
    assert_eq!(refactor_at(text, "x = 1", INLINE), None);
    assert_eq!(refactor_at(text, "Soma();\ndefinir", INLINE), None);

    // No comando sem bloco de um `se` só cabe um comando, então os da função vão num bloco.
    let single =
        "definir funcao F();\ndefinir numero x;\nse (x = 1) F();\nfuncao F(); { x = 2; x = 3; }\n";
    let inlined = refactor_at(single, "F();\nfuncao", INLINE).unwrap();
    assert!(
        inlined.contains("se (x = 1) {\n    x = 2; x = 3;\n}\n"),
        "{inlined}"
    );
    assert!(errors_in(&inlined).is_empty());
    let empty =
        "definir funcao F();\ndefinir numero x;\nse (x = 1) F();\nx = 2;\nF();\nfuncao F(); { }\n";
    assert!(
        refactor_at(empty, "F();\nx", INLINE)
            .unwrap()
            .contains("se (x = 1) { }\n")
    );
    assert!(
        refactor_at(empty, "F();\nfuncao", INLINE)
            .unwrap()
            .contains("x = 2;\n\nfuncao")
    );
}

#[test]
fn embutir_funcao_desfaz_o_extrair_funcao() {
    let extracted = extract_lines(EXTRACT_EXAMPLE, 4, 7).unwrap();
    let inlined = refactor_at(&extracted, "NovaFuncao();\nGravar", INLINE).unwrap();
    // Os comandos voltam para onde estavam. A função fica, agora sem chamada.
    assert!(inlined.starts_with(&format!(
        "definir alfa aMsg;\ndefinir numero nTotal;\ndefinir funcao NovaFuncao();\n{}",
        &EXTRACT_EXAMPLE["definir alfa aMsg;\ndefinir numero nTotal;\n".len()..]
    )));
    assert!(inlined.ends_with("funcao NovaFuncao(); {\n    se (nTotal > 1000) {\n        aMsg = \"Pedido acima do limite\";\n        Mensagem(Retorna, aMsg);\n    }\n}\n"));
}

#[test]
fn embutir_funcao_so_a_que_nao_depende_de_ser_funcao() {
    let offered = |function: &str, call: &str| {
        let text = format!("definir numero x;\n{call}\n{function}\n");
        refactor_at(&text, call, INLINE).is_some()
    };
    assert!(offered("funcao F(); { x = 1; }", "F();"));
    // Parâmetro só existe durante a chamada.
    assert!(!offered("funcao F(numero p); { x = p; }", "F(1);"));
    // `definir`, rótulo e `vapara` ficam na função.
    assert!(!offered("funcao F(); { definir numero y; y = 1; }", "F();"));
    assert!(!offered("funcao F(); { volta: x = 1; }", "F();"));
    assert!(!offered("funcao F(); { vapara fim; }\nfim:", "F();"));
    // `pare` sem laço dentro da função passaria a valer para um laço de fora.
    assert!(!offered("funcao F(); { pare; }", "F();"));
    assert!(offered(
        "funcao F(); { enquanto (x < 3) { x = x + 1; pare; } }",
        "F();"
    ));
    // Comando depois do bloco ainda é da função, e aí o corpo não é só o bloco.
    assert!(!offered("funcao F(); { x = 1; }\nx = 2;", "F();"));
    // Função do ERP e função que não está no arquivo não têm corpo aqui.
    assert!(!offered("", "IniciarTransacao();"));
    assert!(!offered("", "NaoExiste();"));
    // A chamada tem que ser o comando, sem argumento, numa função sem parâmetro.
    assert!(!offered("funcao F(); { x = 1; }", "x = F();"));
    assert!(!offered("funcao F(); { x = 1; }", "F(1);"));
    assert!(!offered("funcao F(numero p); { x = 1; }", "F();"));
    // Duas implementações com o mesmo nome deixam em dúvida qual vale.
    assert!(!offered(
        "funcao F(); { x = 1; }\nfuncao F(); { x = 2; }",
        "F();"
    ));
}

#[test]
fn mover_e_tirar_parametro_da_funcao() {
    let text = "Definir Funcao F(Numero pA, Alfa pB, Numero pC);\n\
                definir alfa a; definir numero n;\n\
                F(1, \"x\", 3);\n\
                F(n, a, n + 1);\n\
                funcao F(Numero pA, Alfa pB, Numero pC); {\n  n = pA + pC;\n}\n";
    let moved = refactor_at(text, "pB", "Mover pB para a direita").unwrap();
    assert_eq!(
        moved,
        "Definir Funcao F(Numero pA, Numero pC, Alfa pB);\n\
         definir alfa a; definir numero n;\n\
         F(1, 3, \"x\");\n\
         F(n, n + 1, a);\n\
         funcao F(Numero pA, Numero pC, Alfa pB); {\n  n = pA + pC;\n}\n"
    );
    assert!(errors_in(&moved).is_empty());
    // Mover de volta, a partir da implementação, desfaz.
    assert_eq!(
        refactor_at(&moved, "pB);", "Mover pB para a esquerda").unwrap(),
        text
    );
    let removed = refactor_at(text, "pB", "Tirar o parâmetro pB").unwrap();
    assert_eq!(
        removed,
        "Definir Funcao F(Numero pA, Numero pC);\n\
         definir alfa a; definir numero n;\n\
         F(1, 3);\n\
         F(n, n + 1);\n\
         funcao F(Numero pA, Numero pC); {\n  n = pA + pC;\n}\n"
    );
    assert!(errors_in(&removed).is_empty());
    // O parâmetro que o corpo usa não sai, e o das pontas não passa da ponta.
    assert!(refactor_at(text, "pA", "Tirar o parâmetro pA").is_none());
    assert!(refactor_at(text, "pA", "Mover pA para a esquerda").is_none());
    assert!(refactor_at(text, "pC", "Mover pC para a direita").is_none());
    // O argumento com uma chamada dentro não sai, porque a chamada deixaria de rodar, nem troca
    // de lugar, porque mudaria a ordem das chamadas. O outro par continua podendo trocar.
    let with_call = text.replace("F(1, \"x\", 3)", "F(1, G(), 3)");
    assert!(refactor_at(&with_call, "pB", "Tirar o parâmetro pB").is_none());
    assert!(refactor_at(&with_call, "pB", "Mover pB para a direita").is_none());
    assert!(refactor_at(&with_call, "pA", "Mover pA para a esquerda").is_none());
    // Uma chamada da mesma função dentro do argumento não deixa trocar.
    let nested = text.replace("F(n, a, n + 1)", "F(n, a, F(1, \"y\", 2))");
    assert!(refactor_at(&nested, "pB", "Mover pB para a direita").is_none());
    // O parâmetro citado num texto, como o `:pC` de um SQL, não sai.
    let sql = "Definir Funcao H(Numero pA, Numero pC);\ndefinir cursor c;\nH(1, 2);\n\
               funcao H(Numero pA, Numero pC); {\n  c.SQL \"SELECT A FROM T WHERE B = :pC\";\n  pA = 1;\n}\n";
    assert!(refactor_at(sql, "pC", "Tirar o parâmetro pC").is_none());
    // Uma chamada com argumento a menos deixa a função sem as ações.
    let short = text.replace("F(1, \"x\", 3)", "F(1, \"x\")");
    assert!(refactor_at(&short, "pB", "Mover pB para a direita").is_none());
    // O único parâmetro sai com os parênteses vazios.
    let single = "Definir Funcao G(Numero pX);\nG(1);\nfuncao G(Numero pX); { }\n";
    assert_eq!(
        refactor_at(single, "pX", "Tirar o parâmetro pX").unwrap(),
        "Definir Funcao G();\nG();\nfuncao G(); { }\n"
    );
}

#[test]
fn tirar_parametro_muda_as_chamadas_das_regras_seguintes_do_formulario_sgi() {
    let base = std::env::temp_dir().join(format!("senior-lsp-sgi-param-{}", std::process::id()));
    let form = base.join("Formulários SGI/interface/F1");
    let action = form.join("actions/A1");
    std::fs::create_dir_all(&action).unwrap();
    let root = form.join("rule.txt");
    let text = "definir funcao Atualiza(numero pA, numero pB);\nfuncao Atualiza(numero pA, numero pB); { pA = 1; }";
    std::fs::write(&root, text).unwrap();
    std::fs::write(action.join("rule.txt"), "Atualiza(1, 2);\nAtualiza(3, 4);").unwrap();
    let root_uri = crate::form::uri_from_path(&root);
    let action_uri = crate::form::uri_from_path(&action.join("rule.txt"));

    let (mut editor, _) = Editor::start(None);
    editor.open(&root_uri, 1, text);
    let response = editor.request(
        lsp_types::request::CodeActionRequest::METHOD,
        json!({ "textDocument": { "uri": root_uri },
                "range": { "start": { "line": 0, "character": 43 },
                           "end": { "line": 0, "character": 43 } },
                "context": { "diagnostics": [] } }),
    );
    let actions = response.response_result.unwrap();
    let action = actions
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["title"] == "Tirar o parâmetro pB")
        .cloned()
        .expect("sem a ação de tirar o parâmetro");
    editor.stop();
    std::fs::remove_dir_all(&base).unwrap();
    let edits = &action["edit"]["changes"][action_uri.as_str()];
    let found: Vec<(u64, u64, u64, &str)> = edits
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            (
                e["range"]["start"]["line"].as_u64().unwrap(),
                e["range"]["start"]["character"].as_u64().unwrap(),
                e["range"]["end"]["character"].as_u64().unwrap(),
                e["newText"].as_str().unwrap(),
            )
        })
        .collect();
    // O `, 2` e o `, 4` saem das chamadas da ação.
    assert_eq!(found, [(0, 10, 13, ""), (1, 10, 13, "")]);
}

/// Aplica as edições de `uri` num `WorkspaceEdit` em JSON ao texto.
fn apply_json_edits(text: &str, edit: &serde_json::Value, uri: &str) -> String {
    let offset = |p: &serde_json::Value| {
        text.split_inclusive('\n')
            .take(p["line"].as_u64().unwrap() as usize)
            .map(str::len)
            .sum::<usize>()
            + p["character"].as_u64().unwrap() as usize
    };
    let mut edits: Vec<(usize, usize, String)> = edit["changes"][uri]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            (
                offset(&e["range"]["start"]),
                offset(&e["range"]["end"]),
                e["newText"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    edits.sort_by_key(|e| std::cmp::Reverse(e.0));
    let mut out = text.to_owned();
    for (start, end, new_text) in edits {
        out.replace_range(start..end, &new_text);
    }
    out
}

#[test]
fn acrescentar_parametro_com_as_respostas_do_editor() {
    let text = "definir funcao F(numero pA, alfa pB);\n\
                definir numero n;\n\
                F(1, \"x\");\n\
                funcao F(numero pA, alfa pB); {\n  n = pA;\n}\n";
    let actions_at = |editor: &mut Editor, needle: &str| {
        let ((line, character), _) = span_of(text, needle);
        let response = editor.request(
            lsp_types::request::CodeActionRequest::METHOD,
            json!({ "textDocument": { "uri": RULE },
                    "range": { "start": { "line": line, "character": character },
                               "end": { "line": line, "character": character } },
                    "context": { "diagnostics": [] } }),
        );
        response
            .response_result
            .unwrap()
            .as_array()
            .unwrap()
            .clone()
    };
    // Sem a opção, o editor não sabe perguntar, e a ação não aparece.
    let (mut editor, _) = Editor::start(None);
    editor.open(RULE, 1, text);
    assert!(
        actions_at(&mut editor, "pA")
            .iter()
            .all(|a| !a["title"].as_str().unwrap().starts_with("Acrescentar"))
    );
    editor.stop();

    let (mut editor, _) = Editor::start_with(None, json!({ "acrescentar_parametro": true }));
    editor.open(RULE, 1, text);
    let actions = actions_at(&mut editor, "pA");
    let action = actions
        .iter()
        .find(|a| a["title"] == "Acrescentar parâmetro depois de pA")
        .expect("sem a ação de acrescentar");
    let command = &action["command"];
    assert_eq!(command["command"], "senior-lsp.acrescentarParametro");
    let arguments = command["arguments"].as_array().unwrap().clone();
    assert_eq!(arguments[2], 1);
    let ask = |editor: &mut Editor, at: &serde_json::Value, tipo: &str, nome: &str, valor: &str| {
        editor.request(
            "senior-lsp/acrescentarParametro",
            json!({ "uri": RULE, "position": arguments[1], "at": at,
                    "tipo": tipo, "nome": nome, "valor": valor }),
        )
    };
    let response = ask(&mut editor, &arguments[2], "Data", "pData", "0");
    let added = apply_json_edits(text, &response.response_result.unwrap(), RULE);
    // O tipo segue a caixa dos outros parâmetros, e as chamadas recebem o valor.
    assert_eq!(
        added,
        "definir funcao F(numero pA, data pData, alfa pB);\n\
         definir numero n;\n\
         F(1, 0, \"x\");\n\
         funcao F(numero pA, data pData, alfa pB); {\n  n = pA;\n}\n"
    );
    assert!(errors_in(&added).is_empty());
    // No nome da função, o parâmetro entra no fim.
    let actions = actions_at(&mut editor, "F(numero");
    let end = actions
        .iter()
        .find(|a| a["title"] == "Acrescentar parâmetro no fim")
        .expect("sem a ação de acrescentar no fim");
    assert_eq!(end["command"]["arguments"][2], 2);
    // Nome que já existe, tipo que não existe e valor vazio voltam como erro.
    for (tipo, nome, valor) in [
        ("Numero", "n", "0"),
        ("Texto", "pX", "0"),
        ("Numero", "1x", "0"),
        ("Numero", "pX", " "),
    ] {
        let response = ask(&mut editor, &json!(1), tipo, nome, valor);
        assert!(response.response_result.is_err(), "{tipo} {nome} {valor:?}");
    }
    editor.stop();
}

#[test]
fn destaca_o_laco_com_pare_e_continue_o_se_com_senao_e_o_par_do_bloco() {
    let (mut editor, _) = Editor::start(None);
    let text = "enquanto (a < 3) {\n\
                se (a = 1) Pare; senao Continue;\n\
                para (b = 1; b < 2; b++) { Pare; }\n\
                inicio\nPare;\nfim;\n\
                }";
    editor.open(RULE, 1, text);
    editor.diagnostics();
    let mut at = |line: u32, character: u32| -> Vec<String> {
        let response = editor.request(
            lsp_types::request::DocumentHighlightRequest::METHOD,
            json!({ "textDocument": { "uri": RULE },
                    "position": { "line": line, "character": character } }),
        );
        let list: Vec<lsp_types::DocumentHighlight> =
            serde_json::from_value(response.response_result.unwrap()).unwrap();
        list.iter()
            .map(|h| format!("{}:{}", h.range.start.line, h.range.start.character))
            .collect()
    };
    // O enquanto e os Pare e Continue dele, sem o Pare do para de dentro.
    let laco = ["0:0", "1:11", "1:23", "4:0"];
    assert_eq!(at(0, 3), laco);
    assert_eq!(at(1, 13), laco);
    // O para de dentro tem o Pare dele.
    assert_eq!(at(2, 1), ["2:0", "2:27"]);
    // O se e o senao.
    assert_eq!(at(1, 1), ["1:0", "1:17"]);
    assert_eq!(at(1, 19), ["1:0", "1:17"]);
    // A chave e o par, e o inicio e o fim.
    assert_eq!(at(0, 17), ["0:17", "6:0"]);
    assert_eq!(at(6, 0), ["0:17", "6:0"]);
    assert_eq!(at(3, 2), ["3:0", "5:0"]);
    assert_eq!(at(5, 1), ["3:0", "5:0"]);
    editor.stop();
}

#[test]
fn progresso_da_analise_da_pasta() {
    let base = std::env::temp_dir().join(format!("senior-lsp-progresso-{}", std::process::id()));
    for i in 1..=3 {
        let rule = base.join(format!("regras/R{i}.LSP/Rule.txt"));
        std::fs::create_dir_all(rule.parent().unwrap()).unwrap();
        std::fs::write(&rule, "x = 1;").unwrap();
    }
    // O JSON de modelo conta uma vez, quando o modelo é analisado. As três regras vão juntas para
    // a mesma thread e contam de uma vez.
    let model = base.join("Modelos/M1.GER/Base_Structure.json");
    std::fs::create_dir_all(model.parent().unwrap()).unwrap();
    std::fs::write(&model, "{}").unwrap();
    let folder = crate::form::uri_from_path(&base);
    let (editor, _) = Editor::start_with(
        None,
        json!({ "analisar_pasta": true, "workDoneProgress": true,
                "workspaceFolders": [{ "uri": folder, "name": "x" }] }),
    );
    let mut seen = Vec::new();
    loop {
        match editor.recv() {
            Message::Request(r) => seen.push(r.method),
            Message::Notification(n) if n.method == "$/progress" => {
                let kind = n.params["value"]["kind"].as_str().unwrap().to_owned();
                let message = n.params["value"]["message"]
                    .as_str()
                    .unwrap_or("")
                    .to_owned();
                let percentage = &n.params["value"]["percentage"];
                seen.push(format!("{kind} {message} {percentage}"));
                if kind == "end" {
                    break;
                }
            }
            _ => {}
        }
    }
    editor.stop();
    std::fs::remove_dir_all(&base).unwrap();
    assert_eq!(
        seen,
        [
            "window/workDoneProgress/create",
            "begin 0 de 4 0",
            "report 3 de 4 75",
            "report 4 de 4 100",
            "end 4 arquivos analisados null"
        ]
    );
}

#[test]
fn formata_a_indentacao_pelo_pedido_do_editor() {
    let (mut editor, _) = Editor::start(None);
    let text = "se (a = 1) {\nx = 1;\ny = 2;\n}\n";
    editor.open(RULE, 1, text);
    editor.diagnostics();
    assert_eq!(editor.capabilities["documentFormattingProvider"], true);
    assert_eq!(editor.capabilities["documentRangeFormattingProvider"], true);
    let response = editor.request(
        lsp_types::request::Formatting::METHOD,
        json!({ "textDocument": { "uri": RULE },
                "options": { "tabSize": 4, "insertSpaces": true } }),
    );
    let edits = response.response_result.unwrap();
    let mut changes = serde_json::Map::new();
    changes.insert(RULE.to_owned(), edits.clone());
    let edit = json!({ "changes": changes });
    assert_eq!(
        apply_json_edits(text, &edit, RULE),
        "se (a = 1) {\n    x = 1;\n    y = 2;\n}\n"
    );
    // Só o trecho pedido, a segunda linha.
    let response = editor.request(
        lsp_types::request::RangeFormatting::METHOD,
        json!({ "textDocument": { "uri": RULE },
                "range": { "start": { "line": 1, "character": 0 }, "end": { "line": 1, "character": 3 } },
                "options": { "tabSize": 2, "insertSpaces": true } }),
    );
    let edits = response.response_result.unwrap();
    assert_eq!(edits.as_array().unwrap().len(), 1);
    assert_eq!(edits[0]["range"]["start"]["line"], 1);
    assert_eq!(edits[0]["newText"], "  ");
    // Com erro de sintaxe, nada.
    editor.change(RULE, 2, "se (a = 1) {\nx = ;\n}\n");
    editor.diagnostics();
    let response = editor.request(
        lsp_types::request::Formatting::METHOD,
        json!({ "textDocument": { "uri": RULE },
                "options": { "tabSize": 2, "insertSpaces": true } }),
    );
    assert!(response.response_result.unwrap().is_null());
    editor.stop();
}

#[test]
fn formata_ao_digitar_o_fechamento() {
    let (mut editor, _) = Editor::start(None);
    let trigger = &editor.capabilities["documentOnTypeFormattingProvider"];
    assert_eq!(trigger["firstTriggerCharacter"], "}");
    let text = "se (a = 1) {\n  x = 1;\n  }\n";
    editor.open(RULE, 1, text);
    editor.diagnostics();
    let response = editor.request(
        lsp_types::request::OnTypeFormatting::METHOD,
        json!({ "textDocument": { "uri": RULE }, "position": { "line": 2, "character": 3 },
                "ch": "}", "options": { "tabSize": 2, "insertSpaces": true } }),
    );
    let edits = response.response_result.unwrap();
    assert_eq!(edits.as_array().unwrap().len(), 1);
    assert_eq!(edits[0]["range"]["start"]["line"], 2);
    assert_eq!(edits[0]["newText"], "");
    editor.stop();
}

#[test]
fn formatacao_so_com_o_recuo_pelo_senior_lsp_json() {
    let text = "se(a=1) {\nx=1;\n}\n";
    let (base, config, uri) = pasta_com_config(
        "formato",
        r#"{ "format": { "spaces": false } }"#,
        "regras/R1.LSP/Rule.txt",
        text,
    );
    let (mut editor, _) = Editor::start(None);
    editor.open(&uri, 1, text);
    editor.diagnostics();
    let format = |editor: &mut Editor| {
        let response = editor.request(
            lsp_types::request::Formatting::METHOD,
            json!({ "textDocument": { "uri": uri },
                    "options": { "tabSize": 2, "insertSpaces": true } }),
        );
        let mut changes = serde_json::Map::new();
        changes.insert(uri.clone(), response.response_result.unwrap());
        apply_json_edits(text, &json!({ "changes": changes }), &uri)
    };
    // Só o recuo muda.
    assert_eq!(format(&mut editor), "se(a=1) {\n  x=1;\n}\n");
    // Sem a chave, o espaço dentro da linha também muda.
    std::fs::write(&config, "{}").unwrap();
    config_mudou(&editor, &config);
    assert_eq!(format(&mut editor), "se (a = 1) {\n  x = 1;\n}\n");
    editor.stop();
    std::fs::remove_dir_all(&base).unwrap();
}

#[test]
fn corrigir_tudo_respeita_a_diretiva() {
    let (mut editor, _) = Editor::start(None);
    let text = "definir alfa aSolta;\n@ senior-lsp-disable-next-line SEN068 @\ndefinir alfa aLidaPeloErp;\nx = 1;\n";
    editor.open(RULE, 1, text);
    editor.diagnostics();
    let response = editor.request(
        lsp_types::request::CodeActionRequest::METHOD,
        json!({ "textDocument": { "uri": RULE },
                "range": { "start": { "line": 0, "character": 0 }, "end": { "line": 0, "character": 0 } },
                "context": { "diagnostics": [], "only": ["source.fixAll"] } }),
    );
    let actions = response.response_result.unwrap();
    let action = actions
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["kind"] == "source.fixAll")
        .expect("sem o corrigir tudo");
    // Só a definição sem diretiva sai.
    assert_eq!(
        apply_json_edits(text, &action["edit"], RULE),
        "@ senior-lsp-disable-next-line SEN068 @\ndefinir alfa aLidaPeloErp;\nx = 1;\n"
    );
    editor.stop();
}

#[test]
fn modelos_pos_fixados_envolvem_a_expressao() {
    let completar = |text: &str, line: u32, character: u32| {
        let (mut editor, _) = Editor::start_with(None, json!({ "snippetSupport": true }));
        editor.open(RULE, 1, text);
        let response = editor.request(
            lsp_types::request::Completion::METHOD,
            json!({ "textDocument": { "uri": RULE }, "position": { "line": line, "character": character } }),
        );
        let items: Vec<lsp_types::CompletionItem> =
            serde_json::from_value(response.response_result.unwrap()).unwrap();
        items
            .into_iter()
            .filter(|i| i.filter_text.as_deref().is_some_and(|f| f.contains('.')))
            .collect::<Vec<_>>()
    };
    let edit = |item: &lsp_types::CompletionItem| match &item.text_edit {
        Some(lsp_types::CompletionTextEdit::Edit(e)) => (e.range, e.new_text.clone()),
        _ => panic!("sem troca"),
    };

    // Campo do cursor seguido de `.se`, que troca do começo da expressão até o cursor.
    let text = "definir cursor cur;\ncur.SQL \"SELECT A FROM T\";\ncur.Achou.se\n";
    let found = completar(text, 2, 12);
    assert_eq!(found.len(), 1, "{found:?}");
    let (range, new_text) = edit(&found[0]);
    assert_eq!(
        (range.start.character, range.end.character),
        (0, 12),
        "{range:?}"
    );
    assert_eq!(new_text, "se (cur.Achou) {\n\t$0\n}");
    assert_eq!(found[0].kind, Some(lsp_types::CompletionItemKind::SNIPPET));
    assert_eq!(
        found[0].detail.as_deref(),
        Some("envolve a expressão num se")
    );
    assert_eq!(
        found[0].insert_text_format,
        Some(lsp_types::InsertTextFormat::SNIPPET)
    );
    // Na frente dos outros itens do completar.
    assert_eq!(found[0].sort_text.as_deref(), Some("0se"));

    // Variável numérica, todos os modelos que começam com o que foi digitado.
    let text = "definir numero n;\nn.\n";
    let labels: Vec<_> = completar(text, 1, 2).into_iter().map(|i| i.label).collect();
    assert_eq!(labels, ["se", "enquanto", "para", "mensagem"]);

    // Depois do nome do cursor o ponto é membro, e dentro de texto não há modelo.
    assert!(completar("definir cursor cur;\ncur.se\n", 1, 6).is_empty());
    assert!(completar("definir alfa a;\na = \"x.se\";\n", 1, 9).is_empty());
}

#[test]
fn dica_de_tipo_no_primeiro_uso_do_nome_sem_definir() {
    let (mut editor, _) = Editor::start(None);
    let text = "definir alfa aTxt; definir cursor cur;\n\
                nTotal = 0;\n\
                nTotal = nTotal + 1;\n\
                Mensagem(Retorna, aTxt);\n\
                DesMontaData(DatSis, nDia, nMes, nAno);\n\
                cur.SQL \"SELECT A FROM T\"; cur.AbrirCursor();\n\
                VaPara Fim;\n\
                Fim:\n";
    editor.open(RULE, 1, text);
    let response = editor.request(
        lsp_types::request::InlayHintRequest::METHOD,
        json!({ "textDocument": { "uri": RULE },
                "range": { "start": { "line": 0, "character": 0 },
                           "end": { "line": 99, "character": 0 } } }),
    );
    let hints: Vec<lsp_types::InlayHint> =
        serde_json::from_value(response.response_result.unwrap()).unwrap();
    let found: Vec<String> = hints
        .iter()
        .filter(|h| h.kind == Some(lsp_types::InlayHintKind::TYPE))
        .map(|h| format!("{}:{}", h.position.line, h.position.character))
        .collect();
    // Só o primeiro nTotal. Retorna, DatSis, o cursor, o membro e o rótulo ficam sem dica.
    assert_eq!(found, ["1:6", "4:25", "4:31", "4:37"]);
}

#[test]
fn definir_todos_os_nomes_sem_definir() {
    let (mut editor, _) = Editor::start(None);
    let text =
        "definir alfa aTxt;\nnTotal = 0;\naNome = \"x\";\nMensagem(Retorna, aTxt);\nnTotal = 1;\n";
    editor.open(RULE, 1, text);
    let fixed = apply_fix(&mut editor, text, 1, 1, "Definir os 2 nomes sem definir");
    assert_eq!(
        fixed,
        "definir alfa aTxt;\ndefinir numero nTotal;\ndefinir alfa aNome;\nnTotal = 0;\naNome = \"x\";\n\
         Mensagem(Retorna, aTxt);\nnTotal = 1;\n"
    );
    // A palavra do ERP não tem correção de definir.
    let response = editor.request(
        lsp_types::request::CodeActionRequest::METHOD,
        json!({ "textDocument": { "uri": RULE },
                "range": { "start": { "line": 3, "character": 11 },
                           "end": { "line": 3, "character": 11 } },
                "context": { "diagnostics": [] } }),
    );
    let titles = response.response_result.unwrap().to_string();
    assert!(
        !titles.contains("Retorna;") && !titles.contains("nomes sem definir"),
        "{titles}"
    );
}

#[test]
fn edicao_ligada_entre_declaracao_e_implementacao() {
    let (mut editor, _) = Editor::start(None);
    assert!(editor.capabilities["linkedEditingRangeProvider"] == json!(true));
    assert!(
        editor.capabilities["codeActionProvider"]["codeActionKinds"]
            .as_array()
            .unwrap()
            .contains(&json!("source.fixAll"))
    );
    let text = "Definir Funcao Soma();\nSoma();\nFuncao Soma();\ninicio\nfim;\n";
    editor.open(RULE, 1, text);
    let ranges = |editor: &mut Editor, line: u32, character: u32| {
        let response = editor.request(
            lsp_types::request::LinkedEditingRange::METHOD,
            json!({ "textDocument": { "uri": RULE }, "position": { "line": line, "character": character } }),
        );
        let result: Option<lsp_types::LinkedEditingRanges> =
            serde_json::from_value(response.response_result.unwrap()).unwrap();
        result.map(|r| {
            r.ranges
                .iter()
                .map(|r| (r.start.line, r.start.character, r.end.character))
                .collect::<Vec<_>>()
        })
    };
    let both = Some(vec![(0, 15, 19), (2, 7, 11)]);
    assert_eq!(ranges(&mut editor, 0, 16), both);
    assert_eq!(ranges(&mut editor, 2, 11), both);
    // Na chamada não liga, quem muda as chamadas é o renomear.
    assert_eq!(ranges(&mut editor, 1, 1), None);
}

#[test]
fn opcao_dica_tipo_desliga_so_a_dica_de_tipo() {
    let kinds = |editor: &mut Editor| {
        let response = editor.request(
            lsp_types::request::InlayHintRequest::METHOD,
            json!({ "textDocument": { "uri": RULE },
                    "range": { "start": { "line": 0, "character": 0 },
                               "end": { "line": 9, "character": 0 } } }),
        );
        let hints: Vec<lsp_types::InlayHint> =
            serde_json::from_value(response.response_result.unwrap()).unwrap();
        hints.into_iter().map(|h| h.kind).collect::<Vec<_>>()
    };
    let text = "definir alfa aTxt;\nIntParaAlfa(nValor, aTxt);\n";
    let (mut editor, _) = Editor::start_with(None, json!({ "dica_tipo": false }));
    editor.open(RULE, 1, text);
    let parameter = Some(lsp_types::InlayHintKind::PARAMETER);
    let ty = Some(lsp_types::InlayHintKind::TYPE);
    assert_eq!(kinds(&mut editor), [parameter, parameter]);
    editor.notify(
        DidChangeConfiguration::METHOD,
        json!({ "settings": { "dica_tipo": true } }),
    );
    assert_eq!(kinds(&mut editor), [parameter, ty, parameter]);
}

#[test]
fn modelos_pos_fixados_com_acento_e_objeto_de_outra_regra() {
    let completar = |editor: &mut Editor, uri: &str, line: u32, character: u32| {
        let response = editor.request(
            lsp_types::request::Completion::METHOD,
            json!({ "textDocument": { "uri": uri }, "position": { "line": line, "character": character } }),
        );
        let items: Vec<lsp_types::CompletionItem> =
            serde_json::from_value(response.response_result.unwrap()).unwrap();
        items
            .into_iter()
            .filter(|i| i.filter_text.as_deref().is_some_and(|f| f.contains('.')))
            .collect::<Vec<_>>()
    };

    // O nome acentuado entra inteiro na troca.
    let (mut editor, _) = Editor::start_with(None, json!({ "snippetSupport": true }));
    let text = "definir numero Ação;\nAção.se\n";
    editor.open(RULE, 1, text);
    let found = completar(&mut editor, RULE, 1, 7);
    let Some(lsp_types::CompletionTextEdit::Edit(edit)) = &found[0].text_edit else {
        panic!("sem troca");
    };
    assert_eq!(edit.range.start.character, 0, "{edit:?}");
    assert_eq!(edit.new_text, "se (Ação) {\n\t$0\n}");
    editor.stop();

    // O cursor da regra da raiz da tela é objeto também na ação.
    let base = std::env::temp_dir().join(format!("senior-lsp-posfixo-{}", std::process::id()));
    let form = base.join("Formulários SGI/interface/F1");
    std::fs::create_dir_all(form.join("actions/A1")).unwrap();
    std::fs::write(
        form.join("rule.txt"),
        "definir cursor cur;\ndefinir lista lst;\n",
    )
    .unwrap();
    let action = form.join("actions/A1/rule.txt");
    let text = "cur.\nlst.\n";
    std::fs::write(&action, text).unwrap();
    let uri = crate::form::uri_from_path(&action);
    let (mut editor, _) = Editor::start_with(None, json!({ "snippetSupport": true }));
    editor.open(&uri, 1, text);
    assert!(completar(&mut editor, &uri, 0, 4).is_empty());
    assert!(completar(&mut editor, &uri, 1, 4).is_empty());
    editor.stop();
    std::fs::remove_dir_all(&base).unwrap();
}

#[test]
fn correcoes_com_nome_acentuado_e_edicao_ligada_sem_chamada() {
    let (mut editor, _) = Editor::start(None);
    // O segundo uso, em outra caixa, também tem a correção.
    let text = "Ação = 1;\nAÇÃO = 2;\n";
    editor.open(RULE, 1, text);
    let fixed = apply_fix(&mut editor, text, 1, 1, "Definir Numero Ação;");
    assert_eq!(fixed, "Definir Numero Ação;\nAção = 1;\nAÇÃO = 2;\n");

    let text = "Definir Funcao Soma();\nFuncao Soma();\ninicio\nfim;\n";
    editor.open(RULE, 2, text);
    let response = editor.request(
        lsp_types::request::LinkedEditingRange::METHOD,
        json!({ "textDocument": { "uri": RULE }, "position": { "line": 1, "character": 8 } }),
    );
    let result: lsp_types::LinkedEditingRanges =
        serde_json::from_value(response.response_result.unwrap()).unwrap();
    let ranges: Vec<_> = result
        .ranges
        .iter()
        .map(|r| (r.start.line, r.start.character))
        .collect();
    assert_eq!(ranges, [(0, 15), (1, 7)]);
}

#[test]
fn acoes_seguem_o_nivel_novo_do_senior_lsp_json() {
    // A lista de diagnósticos das ações fica guardada por texto, e o nível novo tem que valer
    // sem o texto mudar.
    let text = "definir numero nSobra;\n";
    let (base, config, uri) = pasta_com_config(
        "acoes-nivel",
        r#"{ "diagnostics": { "SEN068": "off" } }"#,
        "regras/R1.LSP/Rule.txt",
        text,
    );
    let (mut editor, _) = Editor::start(None);
    editor.open(&uri, 1, text);
    editor.diagnostics();
    let titles = |editor: &mut Editor| -> String {
        let response = editor.request(
            lsp_types::request::CodeActionRequest::METHOD,
            json!({ "textDocument": { "uri": uri },
                    "range": { "start": { "line": 0, "character": 16 },
                               "end": { "line": 0, "character": 16 } },
                    "context": { "diagnostics": [] } }),
        );
        response.response_result.unwrap().to_string()
    };
    let before = titles(&mut editor);
    assert!(
        !before.contains("SEN068") && !before.contains("Corrigir o arquivo"),
        "{before}"
    );
    // A segunda vez vem da lista guardada.
    assert_eq!(titles(&mut editor), before);

    std::fs::write(&config, "{}").unwrap();
    config_mudou(&editor, &config);
    editor.diagnostics();
    let after = titles(&mut editor);
    assert!(
        after.contains("SEN068") && after.contains("Corrigir o arquivo"),
        "{after}"
    );
    editor.stop();
    std::fs::remove_dir_all(&base).unwrap();
}

#[test]
fn detalhe_do_completar_pelo_resolve() {
    let text = "Definir Funcao SomaTudo(Numero A);\ndefinir alfa aSoma;\nSo\nfuncao SomaTudo(Numero A); { }\n";
    let items = |editor: &mut Editor| -> Vec<lsp_types::CompletionItem> {
        editor.open(RULE, 1, text);
        let response = editor.request(
            lsp_types::request::Completion::METHOD,
            json!({ "textDocument": { "uri": RULE }, "position": { "line": 2, "character": 2 } }),
        );
        serde_json::from_value(response.response_result.unwrap()).unwrap()
    };
    // Sem a capacidade, o detalhe vem no item, como sempre.
    let (mut editor, _) = Editor::start(None);
    let full = items(&mut editor);
    assert!(full.iter().all(|i| i.detail.is_some() && i.data.is_none()));
    editor.stop();

    let (mut editor, _) = Editor::start_with(None, json!({ "resolveDetail": true }));
    let lazy = items(&mut editor);
    assert_eq!(lazy.len(), full.len());
    for (item, expected) in lazy.into_iter().zip(&full) {
        assert!(item.detail.is_none());
        assert_eq!(item.label, expected.label);
        let response = editor.request(
            lsp_types::request::ResolveCompletionItem::METHOD,
            serde_json::to_value(item).unwrap(),
        );
        let resolved: lsp_types::CompletionItem =
            serde_json::from_value(response.response_result.unwrap()).unwrap();
        assert_eq!(resolved.detail, expected.detail, "{}", expected.label);
    }
    editor.stop();
}

#[test]
fn ignorar_nao_entra_no_meio_de_sql_de_varias_linhas() {
    let (mut editor, _) = Editor::start(None);
    // O SEN076 da coluna não lida cai na terceira linha do SQL, que continua o texto.
    let text = "definir cursor cur; definir numero n;\r\n\
                cur.SQL \"SELECT e075pro.codpro, \\\r\n    e075pro.despro \\\r\n FROM e075pro\";\r\n\
                cur.AbrirCursor();\r\nn = cur.codpro;\r\n";
    editor.open(RULE, 1, text);
    let d = editor.diagnostics();
    let unused = d
        .diagnostics
        .iter()
        .find(|d| d.code == Some(lsp_types::NumberOrString::String("SEN076".to_owned())))
        .expect("SEN076");
    assert_eq!(unused.range.start.line, 2);
    let titles = ignore_titles(&mut editor, 2, 6);
    assert!(!titles.iter().any(|t| t.contains("SEN076")), "{titles:?}");
}

#[test]
fn resolve_do_completar_so_vale_para_a_ultima_lista() {
    let other = "file:///regras/OUTRA.LSP/Rule.txt";
    let (mut editor, _) = Editor::start_with(None, json!({ "resolveDetail": true }));
    // As duas regras com a mesma versão, como na revisão que achou o caso.
    editor.open(RULE, 1, "definir funcao Aaa(Numero x);\nA");
    editor.open(other, 1, "definir funcao Mmm(Numero x);\nM");
    let list = |editor: &mut Editor, uri: &str| -> Vec<lsp_types::CompletionItem> {
        let response = editor.request(
            lsp_types::request::Completion::METHOD,
            json!({ "textDocument": { "uri": uri }, "position": { "line": 1, "character": 1 } }),
        );
        serde_json::from_value(response.response_result.unwrap()).unwrap()
    };
    let resolve = |editor: &mut Editor, item: &lsp_types::CompletionItem| -> Option<String> {
        let response = editor.request(
            lsp_types::request::ResolveCompletionItem::METHOD,
            serde_json::to_value(item).unwrap(),
        );
        serde_json::from_value::<lsp_types::CompletionItem>(response.response_result.unwrap())
            .unwrap()
            .detail
    };
    let first = list(&mut editor, RULE);
    let aaa = first.iter().find(|i| i.label == "Aaa").unwrap().clone();
    let second = list(&mut editor, other);
    let mmm = second.iter().find(|i| i.label == "Mmm").unwrap().clone();
    // O item da lista anterior não recebe o detalhe da outra regra.
    assert_eq!(resolve(&mut editor, &aaa), None);
    assert_eq!(
        resolve(&mut editor, &mmm).as_deref(),
        Some("definir funcao Mmm(Numero x);")
    );
    // Com o texto mudado depois da lista, a definição do arquivo fica sem detalhe, e a função do
    // ERP continua com o dela.
    let items = list(&mut editor, other);
    let mmm = items.iter().find(|i| i.label == "Mmm").unwrap().clone();
    let erp = items
        .iter()
        .find(|i| i.kind == Some(lsp_types::CompletionItemKind::FUNCTION) && i.label != "Mmm")
        .unwrap()
        .clone();
    editor.change(
        other,
        2,
        "definir numero nOutra;\ndefinir funcao Mmm(Numero x);\nM",
    );
    assert_eq!(resolve(&mut editor, &mmm), None);
    assert!(resolve(&mut editor, &erp).is_some(), "{}", erp.label);
}

#[test]
fn lente_de_versao_anterior_nao_pega_outra_funcao_no_mesmo_lugar() {
    let (mut editor, _) = Editor::start(None);
    editor.open(RULE, 1, "Definir Funcao Aaa();\nAaa();\nfuncao Aaa(); { }");
    let response = editor.request(
        lsp_types::request::CodeLensRequest::METHOD,
        json!({ "textDocument": { "uri": RULE } }),
    );
    let lenses: Vec<lsp_types::CodeLens> =
        serde_json::from_value(response.response_result.unwrap()).unwrap();
    assert_eq!(lenses.len(), 1);
    // Outra função passa a começar no mesmo lugar.
    editor.change(RULE, 2, "Definir Funcao Bbb();\nBbb();\nfuncao Bbb(); { }");
    let resolved = resolve_lenses(&mut editor, lenses);
    assert!(resolved[0].command.is_none(), "{:?}", resolved[0].command);
}

#[test]
fn renomear_e_referencias_incluem_o_nome_no_sql() {
    let (mut editor, _) = Editor::start(None);
    let text = "definir numero nCodEmp; definir cursor cur;\n\
                nCodEmp = 1;\n\
                cur.SQL \"SELECT A FROM T WHERE CODEMP = :nCodEmp AND X = ':nCodEmp'\";\n";
    editor.open(RULE, 1, text);
    editor.diagnostics();
    let at = |line: u32, character: u32| json!({ "textDocument": { "uri": RULE }, "position": { "line": line, "character": character } });
    // Do `:nCodEmp` do SQL para a definição, a atribuição e ele mesmo. O que está entre
    // apóstrofos é texto do SQL e fica de fora.
    let mut params = at(2, 44);
    params["context"] = json!({ "includeDeclaration": true });
    let r = editor.request(References::METHOD, params);
    let lines: Vec<u64> = r
        .response_result
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["range"]["start"]["line"].as_u64().unwrap())
        .collect();
    assert_eq!(lines, [0, 1, 2]);
    let r = editor.request(
        lsp_types::request::DocumentHighlightRequest::METHOD,
        at(1, 2),
    );
    assert_eq!(r.response_result.unwrap().as_array().unwrap().len(), 3);

    // Renomear a partir do SQL troca os três, e o SQL continua apontando para a variável.
    let mut params = at(2, 44);
    params["newName"] = json!("nEmp");
    let r = editor.request(Rename::METHOD, params);
    let edits: Vec<lsp_types::TextEdit> =
        serde_json::from_value(r.response_result.unwrap()["changes"][RULE].clone()).unwrap();
    assert_eq!(edits.len(), 3);
    assert!(edits.iter().all(|e| e.new_text == "nEmp"));
}

#[test]
fn renomear_na_tela_inclui_o_sql_das_regras_seguintes() {
    let base = std::env::temp_dir().join(format!("senior-lsp-sql-ren-{}", std::process::id()));
    let form = base.join("Formulários SGI/interface/F1");
    std::fs::create_dir_all(form.join("actions/A1")).unwrap();
    let root = form.join("rule.txt");
    let root_text = "definir numero nCodEmp;\nnCodEmp = 1;";
    std::fs::write(&root, root_text).unwrap();
    // A ação usa a variável da raiz só no SQL, e a `nLocal` dela não conta.
    std::fs::write(
        form.join("actions/A1/rule.txt"),
        "definir cursor cur; definir numero nLocal;\ncur.SQL \"SELECT A FROM T WHERE A = :nCodEmp AND B = :nLocal\";",
    )
    .unwrap();
    let root_uri = crate::form::uri_from_path(&root);
    let action_uri = crate::form::uri_from_path(&form.join("actions/A1/rule.txt"));
    let (mut editor, _) = Editor::start(None);
    editor.open(&root_uri, 1, root_text);
    editor.diagnostics();
    let params = json!({ "textDocument": { "uri": root_uri },
                         "position": { "line": 0, "character": 17 }, "newName": "nEmp" });
    let r = editor.request(Rename::METHOD, params);
    let changes = r.response_result.unwrap()["changes"].clone();
    let action: Vec<lsp_types::TextEdit> =
        serde_json::from_value(changes[action_uri.as_str()].clone()).unwrap();
    assert_eq!(action.len(), 1, "{changes}");
    assert_eq!(action[0].range.start, lsp_types::Position::new(1, 36));
    editor.stop();
    std::fs::remove_dir_all(&base).unwrap();
}

#[test]
fn extrair_nao_tira_o_primeiro_uso_de_um_nome_do_sql() {
    // A linha cria o nome, e o SQL depois dela exige que ele tenha aparecido antes.
    let text =
        "definir cursor cur;\nnCodEmp = 1;\ncur.SQL \"SELECT A FROM T WHERE A = :nCodEmp\";\n";
    assert_eq!(extract_lines(text, 1, 1), None);
    // Com o nome antes do trecho, ele continua aparecendo antes do SQL.
    let text = "definir cursor cur; definir numero nCodEmp;\nnCodEmp = 1;\n\
                cur.SQL \"SELECT A FROM T WHERE A = :nCodEmp\";\n";
    assert!(extract_lines(text, 1, 1).is_some());
}

#[test]
fn renomear_nao_troca_dois_pontos_de_texto_comum() {
    let (mut editor, _) = Editor::start(None);
    let text = "definir alfa mm; definir alfa a; definir cursor cur;\n\
                mm = \"x\";\n\
                FormataData(DatSis, \"hh:mm\", a);\n\
                a = \"Erro:mm\";\n\
                cur.SQL \"SELECT A FROM T WHERE B = :mm\";\n";
    editor.open(RULE, 1, text);
    editor.diagnostics();
    let params = json!({ "textDocument": { "uri": RULE },
                         "position": { "line": 1, "character": 0 }, "newName": "zz" });
    let r = editor.request(Rename::METHOD, params);
    let edits: Vec<lsp_types::TextEdit> =
        serde_json::from_value(r.response_result.unwrap()["changes"][RULE].clone()).unwrap();
    let lines: Vec<u32> = edits.iter().map(|e| e.range.start.line).collect();
    // A definição, a atribuição e o `= :mm` do SQL. O `hh:mm` e o `Erro:mm` são texto.
    assert_eq!(lines, [0, 1, 4]);
}

#[test]
fn renomear_herdada_nao_toca_parametro_de_outra_funcao() {
    let base = std::env::temp_dir().join(format!("senior-lsp-param-ren-{}", std::process::id()));
    let form = base.join("Formulários SGI/interface/F1");
    std::fs::create_dir_all(form.join("actions/A1")).unwrap();
    let root = form.join("rule.txt");
    std::fs::write(
        &root,
        "definir numero x; definir cursor cur; definir funcao f(numero x);\nx = 1;\n\
         funcao f(numero x); {\n  x = x + 1;\n  cur.SQL \"SELECT A FROM T WHERE B = :x\";\n}",
    )
    .unwrap();
    let action = form.join("actions/A1/rule.txt");
    let action_text = "x = 2;";
    std::fs::write(&action, action_text).unwrap();
    let action_uri = crate::form::uri_from_path(&action);
    let root_uri = crate::form::uri_from_path(&root);
    let (mut editor, _) = Editor::start(None);
    editor.open(&action_uri, 1, action_text);
    editor.diagnostics();
    let params = json!({ "textDocument": { "uri": action_uri },
                         "position": { "line": 0, "character": 0 }, "newName": "y" });
    let r = editor.request(Rename::METHOD, params);
    let changes = r.response_result.unwrap()["changes"].clone();
    let root_edits: Vec<lsp_types::TextEdit> =
        serde_json::from_value(changes[root_uri.as_str()].clone()).unwrap();
    // Só o `definir numero x` e o `x = 1`. O parâmetro e o `:x` de dentro de `f` são outra coisa.
    let lines: Vec<u32> = root_edits.iter().map(|e| e.range.start.line).collect();
    assert_eq!(lines, [0, 1], "{changes}");
    editor.stop();
    std::fs::remove_dir_all(&base).unwrap();
}

#[test]
fn nome_no_sql_de_variavel_herdada_e_de_modelo() {
    // Tela: o `:nCodEmp` da ação é a variável da raiz.
    let base = std::env::temp_dir().join(format!("senior-lsp-herdada-sql-{}", std::process::id()));
    let form = base.join("Formulários SGI/interface/F1");
    std::fs::create_dir_all(form.join("actions/A1")).unwrap();
    let root = form.join("rule.txt");
    std::fs::write(&root, "definir numero nCodEmp;\nnCodEmp = 1;").unwrap();
    let action = form.join("actions/A1/rule.txt");
    let action_text =
        "definir cursor cur;\ncur.SQL \"SELECT A FROM T WHERE B = :nCodEmp\";\nnCodEmp = 2;";
    std::fs::write(&action, action_text).unwrap();
    let action_uri = crate::form::uri_from_path(&action);
    let (mut editor, _) = Editor::start(None);
    editor.open(&action_uri, 1, action_text);
    editor.diagnostics();
    let at = |line: u32, character: u32| json!({ "textDocument": { "uri": action_uri }, "position": { "line": line, "character": character } });
    let r = editor.request(PrepareRenameRequest::METHOD, at(1, 39));
    assert!(!r.response_result.unwrap().is_null());
    let mut params = at(1, 39);
    params["context"] = json!({ "includeDeclaration": true });
    let r = editor.request(References::METHOD, params);
    assert_eq!(r.response_result.unwrap().as_array().unwrap().len(), 4);
    // O destaque a partir do SQL e a partir do código marca os dois usos da ação.
    for (line, character) in [(1, 39), (2, 1)] {
        let r = editor.request(
            lsp_types::request::DocumentHighlightRequest::METHOD,
            at(line, character),
        );
        let starts: Vec<(u64, u64)> = r
            .response_result
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .map(|h| {
                (
                    h["range"]["start"]["line"].as_u64().unwrap(),
                    h["range"]["start"]["character"].as_u64().unwrap(),
                )
            })
            .collect();
        assert_eq!(starts, [(1, 36), (2, 0)], "{line}");
    }
    editor.stop();
    std::fs::remove_dir_all(&base).unwrap();

    // Modelo: o `:nY` do SQL entra nas referências da variável.
    let base = std::env::temp_dir().join(format!("senior-lsp-modelo-sql-{}", std::process::id()));
    let model = base.join("Modelos/M1.GER");
    std::fs::create_dir_all(&model).unwrap();
    std::fs::write(model.join("Base_Structure.json"), "{ \"children\": [] }").unwrap();
    let header = r#"{ "children": [ { "rule": { "prop_name": "SOnPrint", "lines": [
  "Definir Numero nY; Definir Cursor cur;",
  "nY = 1;",
  "cur.SQL \"SELECT A FROM T WHERE B = :nY\";"
] } } ] }"#;
    let header_path = model.join("Cabecalho.json");
    std::fs::write(&header_path, header).unwrap();
    let uri = crate::form::uri_from_path(&header_path);
    let (mut editor, _) = Editor::start(None);
    editor.open(&uri, 1, header);
    editor.diagnostics();
    let params = json!({ "textDocument": { "uri": uri },
                         "position": { "line": 2, "character": 4 }, "newName": "nZ" });
    let r = editor.request(Rename::METHOD, params);
    let edits: Vec<lsp_types::TextEdit> =
        serde_json::from_value(r.response_result.unwrap()["changes"][uri.as_str()].clone())
            .unwrap();
    let lines: Vec<u32> = edits.iter().map(|e| e.range.start.line).collect();
    assert_eq!(lines, [1, 2, 3]);
    editor.stop();
    std::fs::remove_dir_all(&base).unwrap();
}

#[test]
fn extrair_aceita_variavel_do_sistema_antes_do_sql() {
    let text = "definir cursor cur; definir numero n;\nn = CodEmp;\n\
                cur.SQL \"SELECT A FROM T WHERE A = :CodEmp\";\n";
    assert!(extract_lines(text, 1, 1).is_some());
}

#[test]
fn resolve_do_completar_com_funcao_de_outra_regra_da_tela() {
    let base = std::env::temp_dir().join(format!("senior-lsp-resolve-tela-{}", std::process::id()));
    let form = base.join("Formulários SGI/interface/F1");
    std::fs::create_dir_all(form.join("actions/A1")).unwrap();
    std::fs::write(
        form.join("rule.txt"),
        "definir funcao RaizSoma(numero x);\nfuncao RaizSoma(numero x); { }",
    )
    .unwrap();
    let action = form.join("actions/A1/rule.txt");
    std::fs::write(&action, "Rai").unwrap();
    let uri = crate::form::uri_from_path(&action);
    let (mut editor, _) = Editor::start_with(None, json!({ "resolveDetail": true }));
    editor.open(&uri, 1, "Rai");
    let response = editor.request(
        lsp_types::request::Completion::METHOD,
        json!({ "textDocument": { "uri": uri }, "position": { "line": 0, "character": 3 } }),
    );
    let items: Vec<lsp_types::CompletionItem> =
        serde_json::from_value(response.response_result.unwrap()).unwrap();
    let item = items.into_iter().find(|i| i.label == "RaizSoma").unwrap();
    // Com a lista aberta, a ação muda e a herança da tela continua a mesma.
    editor.change(&uri, 2, "Raiz");
    let response = editor.request(
        lsp_types::request::ResolveCompletionItem::METHOD,
        serde_json::to_value(item).unwrap(),
    );
    let resolved: lsp_types::CompletionItem =
        serde_json::from_value(response.response_result.unwrap()).unwrap();
    assert_eq!(
        resolved.detail.as_deref(),
        Some("definir funcao RaizSoma(numero x);")
    );

    // Com a raiz mudada no disco, a herança é outra, e o item da lista anterior fica sem detalhe.
    let response = editor.request(
        lsp_types::request::Completion::METHOD,
        json!({ "textDocument": { "uri": uri }, "position": { "line": 0, "character": 4 } }),
    );
    let items: Vec<lsp_types::CompletionItem> =
        serde_json::from_value(response.response_result.unwrap()).unwrap();
    let item = items.into_iter().find(|i| i.label == "RaizSoma").unwrap();
    std::thread::sleep(std::time::Duration::from_millis(30));
    std::fs::write(
        form.join("rule.txt"),
        "definir funcao Antes();\ndefinir funcao RaizSoma(numero x);\nfuncao RaizSoma(numero x); { }",
    )
    .unwrap();
    editor.change(&uri, 3, "Raiz");
    let response = editor.request(
        lsp_types::request::ResolveCompletionItem::METHOD,
        serde_json::to_value(item).unwrap(),
    );
    let resolved: lsp_types::CompletionItem =
        serde_json::from_value(response.response_result.unwrap()).unwrap();
    assert_eq!(resolved.detail, None);
    editor.stop();
    std::fs::remove_dir_all(&base).unwrap();
}

#[test]
fn completar_membros_de_tabela_e_campos_da_lista() {
    let members = |text: &str, line: u32, character: u32| -> Vec<(String, Option<String>)> {
        let (mut editor, _) = Editor::start(None);
        editor.open(RULE, 1, text);
        let response = editor.request(
            lsp_types::request::Completion::METHOD,
            json!({ "textDocument": { "uri": RULE }, "position": { "line": line, "character": character } }),
        );
        let items: Vec<lsp_types::CompletionItem> =
            serde_json::from_value(response.response_result.unwrap()).unwrap();
        items
            .into_iter()
            .filter(|i| i.kind == Some(lsp_types::CompletionItemKind::FIELD))
            .map(|i| (i.label, i.detail))
            .collect()
    };
    // As colunas da `definir tabela`, com o tipo, depois do índice.
    let text = "Definir Tabela t[2] = { Alfa aNome[10]; Numero nVal; Data dDia; };\nt[1].";
    let mut found = members(text, 1, 5);
    found.sort();
    assert_eq!(
        found,
        [
            ("aNome".to_owned(), Some("alfa campo da tabela".to_owned())),
            ("dDia".to_owned(), Some("data campo da tabela".to_owned())),
            ("nVal".to_owned(), Some("numero campo da tabela".to_owned())),
        ]
    );
    // Os campos criados com AdicionarCampo, com o tipo, e o filtro pelo começo digitado.
    let text = "Definir Lista l;\nl.AdicionarCampo(\"CodEmp\", Numero);\n\
                l.AdicionarCampo(\"Nome\", Alfa, 40);\nl.AdicionarCampo(nada, Alfa);\nl.Co";
    let found = members(text, 4, 4);
    assert_eq!(
        found,
        [(
            "CodEmp".to_owned(),
            Some("numero campo da lista".to_owned())
        )]
    );
    // Cada tipo, e só os campos desta lista criados com AdicionarCampo e nome em texto.
    let text = "Definir Lista l; Definir Lista m;\nl.AdicionarCampo(\"A\", Alfa);\n\
                l.AdicionarCampo(\"D\", Data);\nl.AdicionarCampo(\"X\", Outro);\n\
                l.AdicionarCampo(1, Alfa);\nm.AdicionarCampo(\"M\", Alfa);\n\
                l.Outra(\"O\", Alfa);\nl.";
    let mut found = members(text, 7, 2);
    found.sort();
    assert_eq!(
        found,
        [
            ("A".to_owned(), Some("alfa campo da lista".to_owned())),
            ("D".to_owned(), Some("data campo da lista".to_owned())),
            ("X".to_owned(), Some("campo da lista".to_owned())),
        ]
    );
}

#[test]
fn mensagem_do_que_falta_na_sintaxe() {
    let falta = |text: &str| {
        let (editor, _) = Editor::start(None);
        editor.open(RULE, 1, text);
        let found: Vec<(String, Option<String>)> = editor
            .diagnostics()
            .diagnostics
            .into_iter()
            .filter(|d| d.code == Some(lsp_types::NumberOrString::String("SEN020".to_owned())))
            .map(|d| (d.message, d.source))
            .collect();
        editor.stop();
        found
    };
    let s = |m: &str| (m.to_owned(), Some("senior-lsp".to_owned()));
    for (text, message) in [
        ("x = 1\n", "Falta \";\"."),
        ("x = (1;\n", "Falta \")\"."),
        ("se x = 1) x = 2;\n", "Falta \"(\"."),
        ("definir alfa a[2];\na[1 = 1;\n", "Falta \"]\"."),
        (
            "definir funcao f();\nfuncao f(); { x = 1;\n",
            "Falta \"}\".",
        ),
        ("f(1 2);\n", "Falta \",\"."),
        ("definir tabela t = x;\n", "Falta \"{\"."),
        ("x 1;\n", "Falta \"=\"."),
        ("definir numero;\n", "Falta um nome."),
    ] {
        assert_eq!(falta(text).first(), Some(&s(message)), "{text}");
    }
}

#[test]
fn diretiva_de_identificador_sem_aviso_quando_bem_escrita() {
    let avisos = |text: &str| -> Vec<String> {
        let (editor, _) = Editor::start(None);
        editor.open(RULE, 1, text);
        let d = editor.diagnostics();
        editor.stop();
        d.diagnostics
            .into_iter()
            .filter_map(|d| match d.code {
                Some(lsp_types::NumberOrString::String(c)) if c == "SEN072" => Some(d.message),
                _ => None,
            })
            .collect()
    };
    // Código que não está no catálogo, mas no formato, também passa.
    assert!(
        avisos("@ senior-lsp-identificador CPR-420APROC01, CPR-999NOVO001 @\nx = 1;").is_empty()
    );
    let errado = avisos("@ senior-lsp-identificador 420APROC01 @\nx = 1;");
    assert_eq!(errado.len(), 1);
    assert!(
        errado[0].contains("não é um código de identificador"),
        "{errado:?}"
    );
}

#[test]
fn completar_codigo_da_diretiva_de_identificador() {
    // Itens no ponto marcado com `|`, com o trecho que o código troca.
    let itens = |source: &str| -> Vec<(String, String, Option<String>)> {
        let at = source.find('|').unwrap();
        let text = source.replacen('|', "", 1);
        let line = text[..at].matches('\n').count() as u32;
        let character = (at - text[..at].rfind('\n').map_or(0, |p| p + 1)) as u32;
        let (mut editor, _) = Editor::start(None);
        editor.open(RULE, 1, &text);
        let response = editor.request(
            lsp_types::request::Completion::METHOD,
            json!({ "textDocument": { "uri": RULE },
                    "position": { "line": line, "character": character } }),
        );
        let items: Vec<lsp_types::CompletionItem> =
            serde_json::from_value(response.response_result.unwrap()).unwrap();
        editor.stop();
        items
            .into_iter()
            .map(|i| {
                let troca = match i.text_edit {
                    Some(lsp_types::CompletionTextEdit::Edit(e)) => {
                        let linha = text.lines().nth(e.range.start.line as usize).unwrap();
                        linha[e.range.start.character as usize..e.range.end.character as usize]
                            .to_owned()
                    }
                    _ => "?".to_owned(),
                };
                (i.label, troca, i.detail)
            })
            .collect()
    };
    let dois = itens("@ senior-lsp-identificador CPR-420APROC0| @\nx = 1;");
    let rotulos: Vec<_> = dois.iter().map(|i| (i.0.as_str(), i.1.as_str())).collect();
    assert_eq!(
        rotulos,
        [
            ("CPR-420APROC01", "CPR-420APROC0"),
            ("CPR-420APROC02", "CPR-420APROC0")
        ]
    );
    assert!(
        dois[0]
            .2
            .as_deref()
            .unwrap()
            .starts_with("Indicar se deve ser gerado controle")
    );
    assert!(dois[0].2.as_deref().unwrap().ends_with('…'));
    // Logo depois do nome, todos. O que a diretiva já cita sai da lista.
    assert_eq!(itens("@ senior-lsp-identificador | @").len(), 1695);
    let resto = itens("@ senior-lsp-identificador CPR-420APROC01, cpr-420aproc0| @");
    assert_eq!(
        resto.iter().map(|i| i.0.as_str()).collect::<Vec<_>>(),
        ["CPR-420APROC02"]
    );
    // No meio do código, a troca leva a palavra inteira, e a caixa não importa.
    let meio = itens("@ SENIOR-LSP-IDENTIFICADOR cpr-420aproc|0 @");
    assert_eq!(
        (meio[0].0.as_str(), meio[0].1.as_str()),
        ("CPR-420APROC01", "cpr-420aproc0")
    );
    // Comentário de bloco e comentário ainda sem fechar também valem.
    assert_eq!(
        itens("/* senior-lsp-identificador CPR-420APROC0| */").len(),
        2
    );
    assert_eq!(
        itens("x = 1;\n@ senior-lsp-identificador CPR-420APROC0|").len(),
        2
    );
    assert_eq!(
        itens("x = 1;\n/* senior-lsp-identificador CPR-420APROC0|").len(),
        2
    );
    // Dentro do delimitador que abre o comentário também não.
    assert!(itens("/|* senior-lsp-identificador CPR-420APROC0 */").is_empty());
    // No nome da diretiva, num comentário qualquer e fora do comentário, não sai identificador.
    assert!(itens("@ senior-lsp-identifica| @").is_empty());
    assert!(itens("@ outro texto CPR-420AP| @").is_empty());
    assert!(
        !itens("definir numero nCPR;\nnC|")
            .iter()
            .any(|i| i.0.starts_with("CPR-"))
    );
}

#[test]
fn variaveis_do_identificador_valem_como_definidas() {
    let avisos = |text: &str| -> Vec<(String, String)> {
        let (editor, _) = Editor::start(None);
        editor.open(RULE, 1, text);
        let d = editor.diagnostics();
        editor.stop();
        d.diagnostics
            .into_iter()
            .map(|x| {
                let line = text.lines().nth(x.range.start.line as usize).unwrap();
                let code = match x.code {
                    Some(lsp_types::NumberOrString::String(c)) => c,
                    _ => String::new(),
                };
                let trecho =
                    &line[x.range.start.character as usize..x.range.end.character as usize];
                (code, trecho.to_owned())
            })
            .collect()
    };
    let s = |code: &str, trecho: &str| (code.to_owned(), trecho.to_owned());
    let corpo = "definir alfa a; definir numero n;\na = VSCodEmp;\nn = VSTnsPro;\nVSExiApr = \"SIM\";\na = xyz;\n";
    // Com a diretiva, cada variável tem o tipo do catálogo. Com todos os códigos no catálogo, o
    // nome que não é variável deles é número, como o compilador cria.
    assert_eq!(
        avisos(&format!(
            "@ senior-lsp-identificador CPR-420APROC01 @\n{corpo}"
        )),
        [
            s("SEN043", "VSCodEmp"),
            s("SEN045", "VSTnsPro"),
            s("SEN043", "xyz")
        ]
    );
    // Sem a diretiva, nada se sabe dessas variáveis.
    assert!(avisos(corpo).is_empty());
    // A variável que o identificador passa ora alfa, ora número, não tem o tipo conferido.
    let misto = "@ senior-lsp-identificador ZZZ-000MISTO01 @\n\
                 definir alfa a; definir numero n;\na = VSMisto;\nn = VSMisto;\n";
    assert!(avisos(misto).is_empty());
    // Com um código fora do catálogo, o nome desconhecido pode ser variável dele.
    assert_eq!(
        avisos(&format!(
            "@ senior-lsp-identificador CPR-420APROC01 CPR-999NOVO001 @\n{corpo}"
        )),
        [s("SEN043", "VSCodEmp"), s("SEN045", "VSTnsPro")]
    );
}

#[test]
fn definir_com_outro_tipo_que_o_identificador_cita_o_identificador() {
    let (editor, _) = Editor::start(None);
    editor.open(
        RULE,
        1,
        "@ senior-lsp-identificador CPR-420APROC01 @\ndefinir alfa VSCodEmp;\nVSCodEmp = \"1\";\n",
    );
    let d = editor.diagnostics();
    editor.stop();
    let sen101: Vec<_> = d
        .diagnostics
        .iter()
        .filter(|d| d.code == Some(lsp_types::NumberOrString::String("SEN101".to_owned())))
        .collect();
    assert_eq!(sen101.len(), 1, "{:?}", d.diagnostics);
    assert_eq!(
        sen101[0].severity,
        Some(lsp_types::DiagnosticSeverity::ERROR)
    );
    assert_eq!(
        sen101[0].message,
        "VSCodEmp vem do identificador CPR-420APROC01 como número, e o mesmo nome com outro tipo \
         não compila (Definição inválida: variável \"VSCODEMP\" já está definida como número)."
    );
}

#[test]
fn tabela_e_campo_que_o_identificador_nao_expoe() {
    let (editor, _) = Editor::start(None);
    editor.open(
        RULE,
        1,
        "@ senior-lsp-identificador VEN-140ALPES01 @\nE140IPV.VlrLiq = 1;\nn = E140NFV.VlrLiq;\n",
    );
    let d = editor.diagnostics();
    editor.stop();
    let mensagem = |code: &str| {
        let code = Some(lsp_types::NumberOrString::String(code.to_owned()));
        let achados: Vec<_> = d.diagnostics.iter().filter(|d| d.code == code).collect();
        assert_eq!(achados.len(), 1, "{:?}", d.diagnostics);
        assert_eq!(
            achados[0].severity,
            Some(lsp_types::DiagnosticSeverity::WARNING)
        );
        achados[0].message.clone()
    };
    assert_eq!(
        mensagem("SEN114"),
        "O identificador VEN-140ALPES01 só lê de volta os campos PESLIQ, PESBRU da tabela \
         E140IPV, e o valor gravado em VlrLiq se perde."
    );
    assert_eq!(
        mensagem("SEN113"),
        "A tabela E140NFV não é exposta pelo identificador VEN-140ALPES01. As tabelas expostas \
         são E115CES, E140IPV."
    );
}

#[test]
fn completar_tabela_exposta_e_os_campos_dela() {
    let completar = |text: &str, line: u32, character: u32| -> Vec<lsp_types::CompletionItem> {
        let (mut editor, _) = Editor::start(None);
        editor.open(RULE, 1, text);
        let response = editor.request(
            lsp_types::request::Completion::METHOD,
            json!({ "textDocument": { "uri": RULE },
                    "position": { "line": line, "character": character } }),
        );
        editor.stop();
        serde_json::from_value(response.response_result.unwrap()).unwrap()
    };
    let diretiva = "@ senior-lsp-identificador VEN-140ALPES01 @\n";
    // As tabelas expostas entram com os nomes, junto das variáveis do identificador.
    let nomes = completar(&format!("{diretiva}n = E14"), 1, 7);
    let tabela = nomes
        .iter()
        .find(|i| i.label == "E140IPV")
        .expect("E140IPV");
    assert_eq!(tabela.kind, Some(lsp_types::CompletionItemKind::STRUCT));
    assert_eq!(
        tabela.detail.as_deref(),
        Some("tabela exposta pelo identificador VEN-140ALPES01")
    );
    assert!(!nomes.iter().any(|i| i.label == "E140NFV"));
    // Só a que começa com o que foi digitado.
    let outro = completar(&format!("{diretiva}n = PES"), 1, 7);
    assert!(!outro.iter().any(|i| i.label == "E140IPV"));
    // Depois do ponto, sem o dicionário, ficam os campos que o identificador lista.
    let campos = completar(&format!("{diretiva}n = E140IPV."), 1, 12);
    assert_eq!(
        campos.iter().map(|i| i.label.as_str()).collect::<Vec<_>>(),
        ["PESLIQ", "PESBRU"]
    );
}

#[test]
fn detalhes_do_completar_e_do_hover_do_identificador() {
    let completar = |text: &str, line: u32, character: u32| -> Vec<lsp_types::CompletionItem> {
        let (mut editor, _) = Editor::start(None);
        editor.open(RULE, 1, text);
        let response = editor.request(
            lsp_types::request::Completion::METHOD,
            json!({ "textDocument": { "uri": RULE },
                    "position": { "line": line, "character": character } }),
        );
        editor.stop();
        serde_json::from_value(response.response_result.unwrap()).unwrap()
    };
    // O código vem como valor, com a finalidade, o número de variáveis e o link.
    let codigos = completar("@ senior-lsp-identificador CPR-420APROC01 @\n", 0, 41);
    assert_eq!(codigos.len(), 1);
    assert_eq!(codigos[0].kind, Some(lsp_types::CompletionItemKind::VALUE));
    let doc = match &codigos[0].documentation {
        Some(lsp_types::Documentation::MarkupContent(m)) => m.value.clone(),
        other => panic!("{other:?}"),
    };
    assert!(doc.ends_with(
        "8 variáveis. [Documentação da Senior](https://documentacao.senior.com.br/\
         gestaoempresarialerp/5.10.4/identificadores_regras/cpr_420aproc01)"
    ));
    // Depois do fim do comentário não é mais a diretiva.
    for text in [
        "@ senior-lsp-identificador CPR-420APROC0 @x",
        "/* senior-lsp-identificador CPR-420APROC0 */x",
    ] {
        let fim = text.len() as u32 - 1;
        assert!(
            !completar(text, 0, fim)
                .iter()
                .any(|i| i.label.starts_with("CPR-")),
            "{text}"
        );
    }
    // A variável do identificador vem como variável, junto das de outras regras, e só a que
    // começa com o que foi digitado.
    let itens = completar(
        "@ senior-lsp-identificador CPR-420APROC02 @\nx = CPRAINS;\n",
        1,
        11,
    );
    let item = itens.iter().find(|i| i.label == "CPRAINSERIR").unwrap();
    assert_eq!(item.kind, Some(lsp_types::CompletionItemKind::VARIABLE));
    assert_eq!(item.sort_text.as_deref(), Some("1cprainserir"));
    assert!(matches!(&item.documentation,
        Some(lsp_types::Documentation::MarkupContent(m)) if m.value.contains("Variável do identificador")));
    assert!(!itens.iter().any(|i| i.label == "CPRNCODEMP"));

    let hover = |text: &str, line: u32, character: u32| -> String {
        let (mut editor, _) = Editor::start(None);
        editor.open(RULE, 1, text);
        let r = editor.request(
            HoverRequest::METHOD,
            json!({ "textDocument": { "uri": RULE },
                    "position": { "line": line, "character": character } }),
        );
        editor.stop();
        r.response_result.unwrap()["contents"]["value"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let url = |page: &str| {
        format!(
            "https://documentacao.senior.com.br/gestaoempresarialerp/5.10.4/identificadores_regras/{page}"
        )
    };
    // Com dois identificadores, os dois links. A descrição sem ponto ganha o ponto.
    assert_eq!(
        hover(
            "@ senior-lsp-identificador CPR-420APROC01 EST-220COEMB01 @\nx = VSCodEmp;\n",
            1,
            5
        ),
        format!(
            "```lsp\nnumero VSCODEMP\n```\nVariável dos identificadores [CPR-420APROC01]({}), \
             [EST-220COEMB01]({}). Código da empresa da ordem de compra.",
            url("cpr_420aproc01"),
            url("est_220coemb01")
        )
    );
    // A data aparece como data, que é o que a documentação diz.
    assert!(
        hover(
            "@ senior-lsp-identificador CPA-501IMPVC01 @\nx = VSDatPgt;\n",
            1,
            5
        )
        .starts_with("```lsp\ndata VSDatPgt\n```")
    );
    // A descrição que termina em parêntese também ganha o ponto antes do retorno.
    assert_eq!(
        hover(
            "@ senior-lsp-identificador CPR-420APROC01 @\nx = VSExiApr;\n",
            1,
            5
        ),
        format!(
            "```lsp\nalfa VSEXIAPR\n```\nVariável do identificador [CPR-420APROC01]({}). \
             Indicativo se exige aprovação (SIM- Exige aprovação, NAO - Não exige aprovação). O \
             ERP lê o valor de volta depois da regra.",
            url("cpr_420aproc01")
        )
    );
}

#[test]
fn sql_e_extracao_com_variavel_do_identificador() {
    let diretiva = "@ senior-lsp-identificador CPR-420APROC01 @\n";
    let corpo = "definir cursor cur; definir numero x;\nx = VSCodEmp;\n\
                 cur.SQL \"SELECT A FROM T WHERE A = :VSCodEmp\";\n";
    // O `:nome` de uma variável do identificador não precisa ter aparecido antes.
    let sen079 = |text: &str| {
        let (editor, _) = Editor::start(None);
        editor.open(RULE, 1, text);
        let d = editor.diagnostics();
        editor.stop();
        d.diagnostics
            .iter()
            .filter(|d| d.code == Some(lsp_types::NumberOrString::String("SEN079".to_owned())))
            .count()
    };
    let so_sql = "definir cursor cur;\ncur.SQL \"SELECT A FROM T WHERE A = :VSCodEmp\";\n";
    assert_eq!(sen079(so_sql), 1);
    assert_eq!(sen079(&format!("{diretiva}{so_sql}")), 0);
    // Extrair a linha que é o primeiro uso do nome só é recusado sem a diretiva.
    assert_eq!(extract_lines(corpo, 1, 1), None);
    assert!(extract_lines(&format!("{diretiva}{corpo}"), 2, 2).is_some());
}

#[test]
fn dica_completar_e_hover_das_variaveis_do_identificador() {
    let diretiva = "@ senior-lsp-identificador CPR-420APROC02 @\n";
    // A dica de tipo sai no nome sem definir, e não na variável do identificador, que aqui não
    // começa com VS. Com a lista real, um nome com VS que não é dela também ganha a dica.
    let dicas = |text: &str| -> Vec<(u32, u32)> {
        let (mut editor, _) = Editor::start(None);
        editor.open(RULE, 1, text);
        let response = editor.request(
            lsp_types::request::InlayHintRequest::METHOD,
            json!({ "textDocument": { "uri": RULE },
                    "range": { "start": { "line": 0, "character": 0 },
                               "end": { "line": 9, "character": 0 } } }),
        );
        let hints: Vec<lsp_types::InlayHint> =
            serde_json::from_value(response.response_result.unwrap()).unwrap();
        editor.stop();
        hints
            .into_iter()
            .filter(|h| h.kind == Some(lsp_types::InlayHintKind::TYPE))
            .map(|h| (h.position.line, h.position.character))
            .collect()
    };
    let corpo = "nValor = CPRNCODEMP;\nVSXyz = 1;\n";
    assert_eq!(dicas(&format!("{diretiva}{corpo}")), [(1, 6), (2, 5)]);
    // Sem a diretiva, a variável do identificador ganha a dica e o nome com VS não.
    assert_eq!(dicas(corpo), [(0, 6), (0, 19)]);

    let (mut editor, _) = Editor::start(None);
    let text = format!("{diretiva}x = CPRAINS;\nCPRNCODEMP = 1;\n");
    editor.open(RULE, 1, &text);
    let response = editor.request(
        lsp_types::request::Completion::METHOD,
        json!({ "textDocument": { "uri": RULE }, "position": { "line": 1, "character": 11 } }),
    );
    let items: Vec<lsp_types::CompletionItem> =
        serde_json::from_value(response.response_result.unwrap()).unwrap();
    let item = items
        .iter()
        .find(|i| i.label == "CPRAINSERIR")
        .expect("CPRAINSERIR");
    assert_eq!(item.detail.as_deref(), Some("alfa CPRAINSERIR"));
    let hover = editor.request(
        HoverRequest::METHOD,
        json!({ "textDocument": { "uri": RULE }, "position": { "line": 2, "character": 3 } }),
    );
    let hover = hover.response_result.unwrap()["contents"]["value"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        hover.starts_with("```lsp\nnumero CPRNCODEMP\n```"),
        "{hover}"
    );
    assert!(
        hover.contains("[CPR-420APROC02](https://documentacao.senior.com.br/"),
        "{hover}"
    );
    editor.stop();

    // O `definir` da própria regra vale antes da variável do identificador.
    let (mut editor, _) = Editor::start(None);
    editor.open(
        RULE,
        1,
        &format!("{diretiva}definir alfa CPRNCODEMP;\nCPRNCODEMP = \"1\";\n"),
    );
    let hover = editor.request(
        HoverRequest::METHOD,
        json!({ "textDocument": { "uri": RULE }, "position": { "line": 2, "character": 3 } }),
    );
    let hover = hover.response_result.unwrap()["contents"]["value"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(hover.contains("definir alfa CPRNCODEMP"), "{hover}");
    editor.stop();

    // A variável que o identificador passa ora alfa, ora número.
    let (mut editor, _) = Editor::start(None);
    editor.open(
        RULE,
        1,
        "@ senior-lsp-identificador ZZZ-000MISTO01 @\nx = VSMisto;\n",
    );
    let hover = editor.request(
        HoverRequest::METHOD,
        json!({ "textDocument": { "uri": RULE }, "position": { "line": 1, "character": 6 } }),
    );
    let hover = hover.response_result.unwrap()["contents"]["value"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        hover.starts_with("```lsp\nalfa ou numero VSMisto\n```"),
        "{hover}"
    );
    assert!(hover.contains("o tipo não é conferido"), "{hover}");
    editor.stop();
}

#[test]
fn capacidades_anunciadas() {
    let (editor, _) = Editor::start(None);
    let caps = &editor.capabilities;
    assert_eq!(caps["codeLensProvider"]["resolveProvider"], json!(true));
    assert_eq!(caps["completionProvider"]["resolveProvider"], json!(true));
    assert_eq!(
        caps["completionProvider"]["triggerCharacters"],
        json!(["."])
    );
    assert_eq!(
        caps["signatureHelpProvider"]["triggerCharacters"],
        json!(["(", ","])
    );
    // Cada recurso que o servidor atende precisa estar anunciado, senão o editor não pede.
    for provider in [
        "definitionProvider",
        "implementationProvider",
        "documentHighlightProvider",
        "documentLinkProvider",
        "selectionRangeProvider",
        "callHierarchyProvider",
        "foldingRangeProvider",
        "inlayHintProvider",
        "referencesProvider",
        "hoverProvider",
        "documentSymbolProvider",
        "workspaceSymbolProvider",
        "renameProvider",
        "semanticTokensProvider",
        "executeCommandProvider",
    ] {
        assert!(
            !caps[provider].is_null() && caps[provider] != json!(false),
            "{provider}"
        );
    }
    editor.stop();
}

#[test]
fn opcao_valida_nao_vira_aviso() {
    let value = json!({ "tbs_producao": "/x/sapiens.tbs", "tbs_teste": "", "dica_tipo": true });
    assert!(super::option_warnings(super::Options(Some(&value))).is_empty());
    let value = json!({ "tbs_producao": 1 });
    assert_eq!(
        super::option_warnings(super::Options(Some(&value))).len(),
        1
    );
}

#[test]
fn outra_opcao_nao_religa_a_dica_de_tipo() {
    let (mut editor, _) = Editor::start_with(None, json!({ "dica_tipo": false }));
    editor.open(RULE, 1, "nValor = 1;\n");
    editor.notify(
        DidChangeConfiguration::METHOD,
        json!({ "settings": { "analisar_pasta": false } }),
    );
    let response = editor.request(
        lsp_types::request::InlayHintRequest::METHOD,
        json!({ "textDocument": { "uri": RULE },
                "range": { "start": { "line": 0, "character": 0 },
                           "end": { "line": 9, "character": 0 } } }),
    );
    let hints: Vec<lsp_types::InlayHint> =
        serde_json::from_value(response.response_result.unwrap()).unwrap();
    assert!(hints.is_empty(), "{hints:?}");
}

#[test]
fn diretiva_no_fim_da_linha_de_codigo_pula_a_linha_em_branco() {
    let (editor, _) = Editor::start(None);
    // A diretiva vale para a próxima linha com código, e a linha em branco depois do `;` não é
    // código.
    let text = "x = 1; @ senior-lsp-disable-next-line SEN060 @\n\nx = 2 e -3;\n";
    editor.open(RULE, 1, text);
    let d = editor.diagnostics();
    assert!(
        !d.diagnostics
            .iter()
            .any(|d| d.code == Some(lsp_types::NumberOrString::String("SEN060".to_owned()))),
        "{:?}",
        d.diagnostics
    );
    // E a diretiva escondeu alguma coisa, sem o aviso de diretiva sem efeito.
    assert!(d.diagnostics.is_empty(), "{:?}", d.diagnostics);
}

#[test]
fn edicao_ligada_de_funcao_so_declarada() {
    let (mut editor, _) = Editor::start(None);
    editor.open(RULE, 1, "Definir Funcao Soma();\nSoma();");
    let response = editor.request(
        lsp_types::request::LinkedEditingRange::METHOD,
        json!({ "textDocument": { "uri": RULE }, "position": { "line": 0, "character": 16 } }),
    );
    assert!(response.response_result.unwrap().is_null());
}

#[test]
fn dicas_de_tipo_no_trecho_e_cada_excecao() {
    let hints = |text: &str, from: u32, to: u32| -> Vec<(u32, u32)> {
        let (mut editor, _) = Editor::start(None);
        editor.open(RULE, 1, text);
        let response = editor.request(
            lsp_types::request::InlayHintRequest::METHOD,
            json!({ "textDocument": { "uri": RULE },
                    "range": { "start": { "line": from, "character": 0 },
                               "end": { "line": to, "character": 0 } } }),
        );
        let hints: Vec<lsp_types::InlayHint> =
            serde_json::from_value(response.response_result.unwrap()).unwrap();
        hints
            .into_iter()
            .filter(|h| h.kind == Some(lsp_types::InlayHintKind::TYPE))
            .map(|h| (h.position.line, h.position.character))
            .collect()
    };
    let text = "nA = 1;\nnB = 2;\nnC = 3;\n";
    // Só as dicas do trecho pedido, com os limites dele.
    assert_eq!(hints(text, 1, 1), []);
    assert_eq!(hints(text, 1, 2), [(1, 2)]);
    assert_eq!(hints(text, 0, 3), [(0, 2), (1, 2), (2, 2)]);
    // Ficam de fora a função chamada, o rótulo do VaPara, o tipo de mensagem, a variável do
    // sistema e a de identificador. Um nome de duas letras com VS na frente é variável comum.
    let text = "Foo();\nVaPara Sai;\nSai:\nMensagem(Erro, \"x\");\nMensagem(Refaz, \"x\");\n\
                n1 = DatSis;\nn2 = VSCodEmp;\nvs = 1;\n";
    assert_eq!(hints(text, 0, 9), [(5, 2), (6, 2), (7, 2)]);
}

#[test]
fn completar_ordem_e_resolve_de_palavra() {
    let (mut editor, _) = Editor::start_with(None, json!({ "resolveDetail": true }));
    editor.open(RULE, 1, "definir numero nSeAlgo;\nse");
    let response = editor.request(
        lsp_types::request::Completion::METHOD,
        json!({ "textDocument": { "uri": RULE }, "position": { "line": 1, "character": 2 } }),
    );
    let items: Vec<lsp_types::CompletionItem> =
        serde_json::from_value(response.response_result.unwrap()).unwrap();
    let local = items.iter().find(|i| i.label == "nSeAlgo");
    assert!(local.is_none(), "o filtro é pelo começo");
    let keyword = items
        .iter()
        .find(|i| i.kind == Some(lsp_types::CompletionItemKind::KEYWORD))
        .unwrap();
    // A palavra da linguagem vem depois das definições, das herdadas e das do ERP.
    assert!(keyword.sort_text.as_deref().unwrap().starts_with('3'));
    let response = editor.request(
        lsp_types::request::ResolveCompletionItem::METHOD,
        serde_json::to_value(keyword).unwrap(),
    );
    let resolved: lsp_types::CompletionItem =
        serde_json::from_value(response.response_result.unwrap()).unwrap();
    assert_eq!(resolved.detail.as_deref(), Some("palavra da linguagem"));
}

#[test]
fn definir_um_nome_so_e_o_tipo_pelo_uso() {
    let titles = |text: &str, line: u32| -> Vec<(String, Option<bool>)> {
        let (mut editor, _) = Editor::start(None);
        editor.open(RULE, 1, text);
        let response = editor.request(
            lsp_types::request::CodeActionRequest::METHOD,
            json!({ "textDocument": { "uri": RULE },
                    "range": { "start": { "line": line, "character": 1 },
                               "end": { "line": line, "character": 1 } },
                    "context": { "diagnostics": [] } }),
        );
        let actions: Vec<lsp_types::CodeActionOrCommand> =
            serde_json::from_value(response.response_result.unwrap()).unwrap();
        actions
            .into_iter()
            .filter_map(|a| match a {
                lsp_types::CodeActionOrCommand::CodeAction(a) if a.title.starts_with("Definir") => {
                    Some((a.title, a.is_preferred))
                }
                _ => None,
            })
            .collect()
    };
    // Um nome só não ganha a ação de definir todos, e a dele é a preferida.
    assert_eq!(
        titles("xNome = \"x\";\n", 0),
        [("Definir Alfa xNome;".to_owned(), Some(true))]
    );
    // O tipo pelo prefixo só vale com maiúscula depois do a ou do d.
    assert_eq!(titles("aux = 1;\n", 0)[0].0, "Definir Numero aux;");
    assert_eq!(titles("dData = 1;\n", 0)[0].0, "Definir Data dData;");
    assert_eq!(titles("dia = 1;\n", 0)[0].0, "Definir Numero dia;");
}

#[test]
fn destaque_e_cursor_no_fim_do_nome_do_sql() {
    let (mut editor, _) = Editor::start(None);
    let text = "definir numero nCodEmp; definir cursor cur;\nnCodEmp = 1;\n\
                cur.SQL \"SELECT A FROM T WHERE B = :nCodEmp\";\n";
    editor.open(RULE, 1, text);
    // O cursor logo depois do nome, no fim do `:nCodEmp`, ainda é o nome.
    let r = editor.request(
        lsp_types::request::DocumentHighlightRequest::METHOD,
        json!({ "textDocument": { "uri": RULE }, "position": { "line": 2, "character": 43 } }),
    );
    let lines: Vec<u64> = r
        .response_result
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["range"]["start"]["line"].as_u64().unwrap())
        .collect();
    assert_eq!(lines, [0, 1, 2]);
}

#[test]
fn dicas_nos_limites_do_trecho_e_da_heranca() {
    let hints = |uri: &str, text: &str, start: (u32, u32), end: (u32, u32)| -> Vec<(u32, u32)> {
        let (mut editor, _) = Editor::start(None);
        editor.open(uri, 1, text);
        let response = editor.request(
            lsp_types::request::InlayHintRequest::METHOD,
            json!({ "textDocument": { "uri": uri },
                    "range": { "start": { "line": start.0, "character": start.1 },
                               "end": { "line": end.0, "character": end.1 } } }),
        );
        let hints: Vec<lsp_types::InlayHint> =
            serde_json::from_value(response.response_result.unwrap()).unwrap();
        hints
            .into_iter()
            .filter(|h| h.kind == Some(lsp_types::InlayHintKind::TYPE))
            .map(|h| (h.position.line, h.position.character))
            .collect()
    };
    // A dica bem no começo e bem no fim do trecho pedido entra.
    assert_eq!(hints(RULE, "nA = 1;\n", (0, 2), (0, 3)), [(0, 2)]);
    assert_eq!(hints(RULE, "nA = 1;\n", (0, 0), (0, 2)), [(0, 2)]);
    // O nome do parâmetro bem no começo e bem no fim do trecho também entra, e fora dele não.
    let params = |start: (u32, u32), end: (u32, u32)| -> Vec<(u32, u32)> {
        let (mut editor, _) = Editor::start(None);
        editor.open(RULE, 1, "definir alfa a;\nIntParaAlfa(1, a);\n");
        let response = editor.request(
            lsp_types::request::InlayHintRequest::METHOD,
            json!({ "textDocument": { "uri": RULE },
                    "range": { "start": { "line": start.0, "character": start.1 },
                               "end": { "line": end.0, "character": end.1 } } }),
        );
        let hints: Vec<lsp_types::InlayHint> =
            serde_json::from_value(response.response_result.unwrap()).unwrap();
        hints
            .into_iter()
            .filter(|h| h.kind == Some(lsp_types::InlayHintKind::PARAMETER))
            .map(|h| (h.position.line, h.position.character))
            .collect()
    };
    assert_eq!(params((0, 0), (9, 0)), [(1, 12), (1, 15)]);
    assert_eq!(params((1, 12), (1, 12)), [(1, 12)]);
    assert_eq!(params((1, 13), (1, 15)), [(1, 15)]);
    assert_eq!(params((1, 16), (1, 20)), []);
    assert_eq!(params((0, 0), (1, 11)), []);
    // O VaPara para um rótulo que não existe não ganha dica.
    assert_eq!(hints(RULE, "VaPara Nada;\n", (0, 0), (9, 0)), []);

    // Na tela, a variável e a função de outra regra não ganham dica.
    let base = std::env::temp_dir().join(format!("senior-lsp-dica-tela-{}", std::process::id()));
    let form = base.join("Formulários SGI/interface/F1");
    std::fs::create_dir_all(form.join("actions/A1")).unwrap();
    std::fs::write(
        form.join("rule.txt"),
        "definir numero nRaiz;\ndefinir funcao FRaiz();\nfuncao FRaiz(); { }",
    )
    .unwrap();
    let action = form.join("actions/A1/rule.txt");
    let text = "nRaiz = 1;\nn1 = FRaiz;\nn2 = MsgErro;\n";
    std::fs::write(&action, text).unwrap();
    let uri = crate::form::uri_from_path(&action);
    // O n1 e o n2 são da ação. O MsgErro é campo de toda tela.
    assert_eq!(hints(&uri, text, (0, 0), (9, 0)), [(1, 2), (2, 2)]);
    std::fs::remove_dir_all(&base).unwrap();
    // Fora da tela, o MsgErro é um nome qualquer.
    assert_eq!(
        hints(RULE, "n2 = MsgErro;\n", (0, 0), (9, 0)),
        [(0, 2), (0, 12)]
    );
}

#[test]
fn definir_pelo_prefixo_alfa_e_diretiva_na_linha_do_codigo() {
    let (mut editor, _) = Editor::start(None);
    let text = "aTexto = 1;\n";
    editor.open(RULE, 1, text);
    let response = editor.request(
        lsp_types::request::CodeActionRequest::METHOD,
        json!({ "textDocument": { "uri": RULE },
                "range": { "start": { "line": 0, "character": 1 },
                           "end": { "line": 0, "character": 1 } },
                "context": { "diagnostics": [] } }),
    );
    assert!(
        response
            .response_result
            .unwrap()
            .to_string()
            .contains("Definir Alfa aTexto;")
    );

    // A diretiva antes do código na mesma linha vale para a próxima linha com código, depois da
    // linha em branco.
    let text = "@ senior-lsp-disable-next-line SEN060 @ y = 1;\n\nx = 2 e -3;\n";
    // Num editor novo, para a publicação ser a deste texto.
    let (editor, _) = Editor::start(None);
    editor.open(RULE, 1, text);
    let d = editor.diagnostics();
    assert_eq!(d.version, Some(1));
    assert!(
        !d.diagnostics
            .iter()
            .any(|d| d.code == Some(lsp_types::NumberOrString::String("SEN060".to_owned()))),
        "{:?}",
        d.diagnostics
    );
    // E a diretiva escondeu alguma coisa, sem o aviso de diretiva sem efeito.
    assert!(d.diagnostics.is_empty(), "{:?}", d.diagnostics);
}

#[test]
fn resolve_de_variavel_de_outra_regra_da_tela() {
    let base = std::env::temp_dir().join(format!("senior-lsp-resolve-var-{}", std::process::id()));
    let form = base.join("Formulários SGI/interface/F1");
    std::fs::create_dir_all(form.join("actions/A1")).unwrap();
    std::fs::write(form.join("rule.txt"), "definir numero nRaizValor;").unwrap();
    let action = form.join("actions/A1/rule.txt");
    std::fs::write(&action, "nRai").unwrap();
    let uri = crate::form::uri_from_path(&action);
    let (mut editor, _) = Editor::start_with(None, json!({ "resolveDetail": true }));
    editor.open(&uri, 1, "nRai");
    let list = |editor: &mut Editor| -> lsp_types::CompletionItem {
        let response = editor.request(
            lsp_types::request::Completion::METHOD,
            json!({ "textDocument": { "uri": uri }, "position": { "line": 0, "character": 4 } }),
        );
        let items: Vec<lsp_types::CompletionItem> =
            serde_json::from_value(response.response_result.unwrap()).unwrap();
        items.into_iter().find(|i| i.label == "nRaizValor").unwrap()
    };
    let resolve = |editor: &mut Editor, item: lsp_types::CompletionItem| {
        let response = editor.request(
            lsp_types::request::ResolveCompletionItem::METHOD,
            serde_json::to_value(item).unwrap(),
        );
        serde_json::from_value::<lsp_types::CompletionItem>(response.response_result.unwrap())
            .unwrap()
            .detail
    };
    let item = list(&mut editor);
    assert_eq!(
        resolve(&mut editor, item).as_deref(),
        Some("definir numero nRaizValor;")
    );
    // Com a raiz mudada no disco, a herança é outra.
    let item = list(&mut editor);
    std::thread::sleep(std::time::Duration::from_millis(30));
    std::fs::write(
        form.join("rule.txt"),
        "definir numero nAntes;\ndefinir numero nRaizValor;",
    )
    .unwrap();
    editor.change(&uri, 2, "nRai");
    assert_eq!(resolve(&mut editor, item), None);
    editor.stop();
    std::fs::remove_dir_all(&base).unwrap();
}

/// Conferências de propriedade, que valem para qualquer regra. Cada ação de edição do servidor,
/// aplicada como o editor aplica, não pode criar erro, e formatar duas vezes dá o mesmo texto.
mod propriedades {
    use super::*;

    /// Aplica as edições sobre `text`, com a coluna em bytes (posição em UTF-8). Na mesma posição,
    /// a que vem antes na lista fica antes no texto, como no protocolo.
    fn aplicar(text: &str, edits: &[lsp_types::TextEdit]) -> String {
        let mut starts = vec![0];
        starts.extend(text.match_indices('\n').map(|(i, _)| i + 1));
        let offset = |p: lsp_types::Position| {
            starts.get(p.line as usize).copied().unwrap_or(text.len()) + p.character as usize
        };
        let mut order: Vec<_> = edits.iter().enumerate().collect();
        order.sort_by_key(|(i, e)| std::cmp::Reverse((offset(e.range.start), *i)));
        let mut out = text.to_owned();
        for (_, e) in order {
            out.replace_range(offset(e.range.start)..offset(e.range.end), &e.new_text);
        }
        out
    }

    struct Regra<'a> {
        editor: Editor,
        nome: &'a str,
        uri: &'a str,
        version: i32,
    }

    impl Regra<'_> {
        /// Troca o texto e devolve os erros e avisos dele, por código, em ordem.
        fn avisos(&mut self, text: &str) -> Vec<(String, i32)> {
            self.version += 1;
            self.editor.change(self.uri, self.version, text);
            loop {
                let d = self.editor.diagnostics();
                if d.uri.as_str() == self.uri && d.version == Some(self.version) {
                    let mut codes: Vec<(String, i32)> = d
                        .diagnostics
                        .into_iter()
                        .filter(|d| {
                            matches!(
                                d.severity,
                                Some(lsp_types::DiagnosticSeverity::ERROR)
                                    | Some(lsp_types::DiagnosticSeverity::WARNING)
                            )
                        })
                        .map(|d| {
                            let Some(lsp_types::NumberOrString::String(code)) = d.code else {
                                unreachable!()
                            };
                            let severity =
                                if d.severity == Some(lsp_types::DiagnosticSeverity::ERROR) {
                                    1
                                } else {
                                    2
                                };
                            (code, severity)
                        })
                        .collect();
                    codes.sort();
                    return codes;
                }
            }
        }

        fn acoes(&mut self, range: lsp_types::Range, only: &str) -> Vec<lsp_types::CodeAction> {
            let response = self.editor.request(
                lsp_types::request::CodeActionRequest::METHOD,
                json!({ "textDocument": { "uri": self.uri }, "range": range,
                        "context": { "diagnostics": [], "only": [only] } }),
            );
            let actions: Vec<lsp_types::CodeActionOrCommand> =
                serde_json::from_value(response.response_result.unwrap_or_default())
                    .unwrap_or_default();
            actions
                .into_iter()
                .filter_map(|a| match a {
                    lsp_types::CodeActionOrCommand::CodeAction(a) => Some(a),
                    _ => None,
                })
                .collect()
        }

        fn edicoes(&self, action: &lsp_types::CodeAction) -> Vec<lsp_types::TextEdit> {
            action
                .edit
                .as_ref()
                .and_then(|e| e.changes.as_ref())
                .and_then(|c| c.get(&uri(self.uri)))
                .cloned()
                .unwrap_or_default()
        }
    }

    /// Erros que `depois` tem a mais que `antes`, por código.
    fn erros_novos(antes: &[(String, i32)], depois: &[(String, i32)]) -> Vec<String> {
        let conta = |lista: &[(String, i32)]| {
            let mut m = std::collections::BTreeMap::<String, usize>::new();
            for (code, severity) in lista {
                if *severity == 1 {
                    *m.entry(code.clone()).or_default() += 1;
                }
            }
            m
        };
        let (antes, depois) = (conta(antes), conta(depois));
        depois
            .into_iter()
            .filter(|(code, n)| antes.get(code).copied().unwrap_or(0) < *n)
            .map(|(code, _)| code)
            .collect()
    }

    /// Quantas vezes cada conferência rodou, para o teste saber que nenhuma passou sem conferir.
    #[derive(Default)]
    pub(super) struct Contagem {
        pub(super) formatou: usize,
        pub(super) corrigiu: usize,
        pub(super) renomeou: usize,
        pub(super) extraiu: usize,
    }

    /// Roda as propriedades numa regra e devolve o que falhou. `amostra` limita quantas linhas
    /// e variáveis cada propriedade experimenta, para o corpus não levar horas.
    pub(super) fn conferir(
        nome: &str,
        endereco: &str,
        text: &str,
        amostra: usize,
        contagem: &mut Contagem,
    ) -> Vec<String> {
        let (editor, _) = Editor::start(Some(vec![PositionEncodingKind::UTF8]));
        editor.open(endereco, 1, text);
        let mut regra = Regra {
            editor,
            nome,
            uri: endereco,
            version: 1,
        };
        let mut falhas = Vec::new();
        let base = regra.avisos(text);
        let tudo = lsp_types::Range::new(
            lsp_types::Position::new(0, 0),
            lsp_types::Position::new(u32::MAX / 2, 0),
        );

        // Formatar duas vezes dá o mesmo texto, sem mudar os avisos.
        let formatar = |regra: &mut Regra| -> Vec<lsp_types::TextEdit> {
            let response = regra.editor.request(
                lsp_types::request::Formatting::METHOD,
                json!({ "textDocument": { "uri": regra.uri },
                        "options": { "tabSize": 4, "insertSpaces": true } }),
            );
            serde_json::from_value(response.response_result.unwrap_or_default()).unwrap_or_default()
        };
        let formatado = aplicar(text, &formatar(&mut regra));
        if formatado != text {
            contagem.formatou += 1;
            if regra.avisos(&formatado) != base {
                falhas.push(format!("{}: formatar mudou os avisos", regra.nome));
            }
            if !formatar(&mut regra).is_empty() {
                falhas.push(format!("{}: formatar de novo ainda muda", regra.nome));
            }
            regra.avisos(text);
        }

        // Corrigir o arquivo não cria erro e converge. Ele corrige em camadas, como o `definir`
        // que fica sem uso depois de outro sair, mas em poucas rodadas não sobra o que corrigir.
        let mut atual = text.to_owned();
        for rodada in 0.. {
            let Some(fix) = regra
                .acoes(tudo, "source.fixAll")
                .into_iter()
                .find(|a| a.kind == Some(lsp_types::CodeActionKind::SOURCE_FIX_ALL))
            else {
                break;
            };
            if rodada == 5 {
                falhas.push(format!("{}: corrigir o arquivo não converge", regra.nome));
                break;
            }
            contagem.corrigiu += 1;
            let corrigido = aplicar(&atual, &regra.edicoes(&fix));
            if corrigido == atual {
                falhas.push(format!("{}: corrigir o arquivo não mudou nada", regra.nome));
                break;
            }
            let depois = regra.avisos(&corrigido);
            for code in erros_novos(&base, &depois) {
                falhas.push(format!("{}: corrigir o arquivo criou {code}", regra.nome));
            }
            atual = corrigido;
        }
        if atual != text {
            regra.avisos(text);
        }

        // Renomear uma variável não muda os erros nem os avisos.
        let tree = crate::parse(text).unwrap();
        let symbols = crate::symbols::Symbols::build(&tree, text);
        let index = crate::line_index::LineIndex::new(text);
        let variaveis: Vec<_> = symbols
            .definitions
            .iter()
            .filter(|d| matches!(d.kind, crate::symbols::DefKind::Variable(_)))
            .take(amostra)
            .collect();
        for (i, def) in variaveis.into_iter().enumerate() {
            let lc = index.line_col(
                text,
                def.name.start(),
                crate::line_index::ColumnEncoding::Utf8,
            );
            let response = regra.editor.request(
                Rename::METHOD,
                json!({ "textDocument": { "uri": regra.uri },
                        "position": { "line": lc.line, "character": lc.col },
                        "newName": format!("zzRenomeado{i}") }),
            );
            let Some(result) = response.response_result.ok().filter(|r| !r.is_null()) else {
                continue;
            };
            let edit: lsp_types::WorkspaceEdit = serde_json::from_value(result).unwrap();
            let edits = edit
                .changes
                .and_then(|c| c.get(&uri(regra.uri)).cloned())
                .unwrap_or_default();
            contagem.renomeou += 1;
            let renomeado = aplicar(text, &edits);
            let depois = regra.avisos(&renomeado);
            if depois != base {
                falhas.push(format!(
                    "{}: renomear {} mudou os avisos de {base:?} para {depois:?}",
                    regra.nome, &text[def.name]
                ));
            }
            regra.avisos(text);
        }

        // Cada extração oferecida não cria erro.
        let linhas: Vec<&str> = text.split('\n').collect();
        let passo = (linhas.len() / amostra.max(1)).max(1);
        for (n, linha) in linhas.iter().enumerate().step_by(passo) {
            let fim = linha.trim_end_matches('\r').len() as u32;
            if fim == 0 {
                continue;
            }
            let range = lsp_types::Range::new(
                lsp_types::Position::new(n as u32, 0),
                lsp_types::Position::new(n as u32, fim),
            );
            let Some(extrair) = regra
                .acoes(range, "refactor.extract")
                .into_iter()
                .find(|a| a.title == "Extrair função")
            else {
                continue;
            };
            contagem.extraiu += 1;
            let extraido = aplicar(text, &regra.edicoes(&extrair));
            let depois = regra.avisos(&extraido);
            for code in erros_novos(&base, &depois) {
                falhas.push(format!(
                    "{}: extrair a linha {} criou {code}",
                    regra.nome,
                    n + 1
                ));
            }
            regra.avisos(text);
        }
        regra.editor.stop();
        falhas
    }
}

#[test]
fn propriedades_das_acoes_nas_regras_do_repositorio() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/regras");
    let mut arquivos: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    arquivos.sort();
    assert!(arquivos.len() >= 3);
    let mut falhas = Vec::new();
    let mut contagem = propriedades::Contagem::default();
    for caminho in &arquivos {
        let text = std::fs::read_to_string(caminho).unwrap();
        let nome = caminho.file_name().unwrap().to_string_lossy().into_owned();
        falhas.extend(propriedades::conferir(
            &nome,
            RULE,
            &text,
            100,
            &mut contagem,
        ));
    }
    assert!(falhas.is_empty(), "{}", falhas.join("\n"));
    // Cada conferência rodou nas regras do repositório, e o teste não passa por falta do que
    // conferir.
    assert!(contagem.formatou > 0, "nenhuma regra mudou ao formatar");
    assert!(contagem.corrigiu > 0, "nenhuma regra tinha o que corrigir");
    assert!(contagem.renomeou > 3, "renomeou {}", contagem.renomeou);
    assert!(contagem.extraiu > 3, "extraiu {}", contagem.extraiu);
}

/// As mesmas conferências nas regras de `SENIOR_CORPUS`, em cp1252, com uma amostra por regra.
///
/// ```sh
/// SENIOR_CORPUS=/caminho/das/regras cargo test --release --lib propriedades_das_acoes_no_corpus -- --ignored --nocapture
/// ```
#[test]
#[ignore = "precisa de SENIOR_CORPUS apontando para uma pasta com regras"]
fn propriedades_das_acoes_no_corpus() {
    let raiz =
        std::env::var_os("SENIOR_CORPUS").expect("defina SENIOR_CORPUS com o caminho das regras");
    let mut arquivos = Vec::new();
    let mut pilha = vec![std::path::PathBuf::from(raiz)];
    while let Some(dir) = pilha.pop() {
        for entrada in std::fs::read_dir(&dir).unwrap() {
            let caminho = entrada.unwrap().path();
            if caminho.is_dir() {
                pilha.push(caminho);
            } else if caminho
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.eq_ignore_ascii_case("rule.txt"))
            {
                arquivos.push(caminho);
            }
        }
    }
    arquivos.sort();
    let mut falhas = Vec::new();
    let mut contagem = propriedades::Contagem::default();
    for caminho in &arquivos {
        let Some(text) = crate::cp1252::decode(&std::fs::read(caminho).unwrap()) else {
            continue;
        };
        if text.len() > 150_000 {
            continue;
        }
        // Com o próprio endereço, para a regra de tela e de modelo ter o tipo e a herança dela.
        let endereco = crate::form::uri_from_path(caminho);
        let nome = caminho.display().to_string();
        let novas = propriedades::conferir(&nome, &endereco, &text, 8, &mut contagem);
        for falha in &novas {
            eprintln!("FALHA {falha}");
        }
        falhas.extend(novas);
    }
    eprintln!(
        "{} regras, {} falhas. Formatou {}, corrigiu {}, renomeou {}, extraiu {}",
        arquivos.len(),
        falhas.len(),
        contagem.formatou,
        contagem.corrigiu,
        contagem.renomeou,
        contagem.extraiu
    );
    assert!(
        falhas.is_empty(),
        "{}",
        falhas[..falhas.len().min(30)].join("\n")
    );
}

#[test]
fn pedido_com_tipos_so_devolve_os_tipos_pedidos() {
    let (mut editor, _) = Editor::start(None);
    // Um definir sem uso (que Corrigir o arquivo tira) e avisos que teriam correção rápida e
    // ação de ignorar.
    let text = "definir alfa aSobra;\nCancel;\nx = 2 e -3;\n";
    editor.open(RULE, 1, text);
    editor.diagnostics();
    let kinds = |editor: &mut Editor, only: Option<serde_json::Value>| -> Vec<Option<String>> {
        let mut context = json!({ "diagnostics": [] });
        if let Some(only) = only {
            context["only"] = only;
        }
        let response = editor.request(
            lsp_types::request::CodeActionRequest::METHOD,
            json!({ "textDocument": { "uri": RULE },
                    "range": { "start": { "line": 0, "character": 0 },
                               "end": { "line": 3, "character": 0 } },
                    "context": context }),
        );
        response
            .response_result
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a["kind"].as_str().map(str::to_owned))
            .collect()
    };
    let all = kinds(&mut editor, None);
    assert!(all.contains(&Some("quickfix".to_owned())), "{all:?}");
    assert!(all.contains(&Some("source.fixAll".to_owned())), "{all:?}");
    // Ao salvar, o VS Code pede só o source.fixAll.
    assert_eq!(
        kinds(&mut editor, Some(json!(["source.fixAll"]))),
        [Some("source.fixAll".to_owned())]
    );
    // O tipo pedido vale também para os de baixo dele.
    let source = kinds(&mut editor, Some(json!(["source"])));
    assert_eq!(source, [Some("source.fixAll".to_owned())]);
    let fixes = kinds(&mut editor, Some(json!(["quickfix"])));
    assert!(
        !fixes.is_empty() && fixes.iter().all(|k| k.as_deref() == Some("quickfix")),
        "{fixes:?}"
    );
}
