//! Pedidos do editor sobre um texto qualquer, numa posição tirada da entrada. Nenhum pedido pode
//! entrar em pânico. O servidor segura o pânico e responde com erro, mas o gancho do libFuzzer
//! derruba o processo antes, e a entrada fica registrada.
//!
//! Um servidor só atende a rodada inteira, e cada entrada é uma versão nova do mesmo documento.
//! Os dois primeiros bytes são a linha e a coluna, o terceiro a ponta do trecho das ações de
//! código, e o resto é a regra.
//!
//! ```sh
//! cargo +nightly fuzz run pedidos -- -rss_limit_mb=2048 -timeout=10 -max_len=8192
//! ```

#![no_main]

use std::sync::{Mutex, OnceLock};

use libfuzzer_sys::fuzz_target;
use lsp_server::{Connection, Message, Notification, Request, RequestId};
use serde_json::{Value, json};

const URI: &str = "file:///regras/FUZZ.LSP/Rule.txt";

struct Client {
    conn: Connection,
    next_id: i32,
    version: i32,
}

impl Client {
    fn start() -> Client {
        let (conn, server) = Connection::memory();
        std::thread::spawn(move || senior_lsp::server::run(server));
        let mut client = Client {
            conn,
            next_id: 0,
            version: 0,
        };
        let tbs = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../tests/fixtures/dicionario-ficticio.tbs"
        );
        client.request(
            "initialize",
            json!({
                "capabilities": {
                    "general": { "positionEncodings": ["utf-16"] },
                    "textDocument": { "completion": { "completionItem": {
                        "snippetSupport": true,
                        "resolveSupport": { "properties": ["detail"] } } } }
                },
                "initializationOptions": { "tbs_producao": tbs }
            }),
        );
        client.notify("initialized", json!({}));
        client
    }

    fn notify(&self, method: &str, params: Value) {
        let notification = Notification::new(method.to_owned(), params);
        self.conn.sender.send(notification.into()).unwrap();
    }

    /// Manda o pedido e espera a resposta dele, deixando de lado as notificações e os pedidos do
    /// servidor.
    fn request(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let id = RequestId::from(self.next_id);
        let request = Request::new(id.clone(), method.to_owned(), params);
        self.conn.sender.send(request.into()).unwrap();
        loop {
            match self.conn.receiver.recv().unwrap() {
                Message::Response(response) if response.id == id => {
                    return response.response_result.unwrap_or(Value::Null);
                }
                _ => {}
            }
        }
    }
}

fn client() -> &'static Mutex<Client> {
    static CLIENT: OnceLock<Mutex<Client>> = OnceLock::new();
    CLIENT.get_or_init(|| Mutex::new(Client::start()))
}

fuzz_target!(|data: &[u8]| {
    let [line, character, end, rest @ ..] = data else {
        return;
    };
    let text = String::from_utf8_lossy(rest);
    let lines = text.split('\n').count() as u32;
    let position = json!({ "line": u32::from(*line) % (lines + 1), "character": character });
    let range_end = json!({ "line": u32::from(*end) % (lines + 1), "character": end });
    let document = json!({ "uri": URI });
    let at = json!({ "textDocument": document, "position": position });

    let mut client = client().lock().unwrap();
    client.version += 1;
    let version = client.version;
    client.notify(
        "textDocument/didOpen",
        json!({ "textDocument": { "uri": URI, "languageId": "lsp-senior",
                                  "version": version, "text": text } }),
    );

    let completion = client.request("textDocument/completion", at.clone());
    let items = completion.as_array().cloned().unwrap_or_default();
    for item in items.into_iter().take(3) {
        client.request("completionItem/resolve", item);
    }
    for method in [
        "textDocument/hover",
        "textDocument/definition",
        "textDocument/implementation",
        "textDocument/documentHighlight",
        "textDocument/signatureHelp",
        "textDocument/prepareRename",
        "textDocument/linkedEditingRange",
        "textDocument/prepareCallHierarchy",
    ] {
        client.request(method, at.clone());
    }
    let mut references = at.clone();
    references["context"] = json!({ "includeDeclaration": true });
    client.request("textDocument/references", references);
    let mut rename = at.clone();
    rename["newName"] = json!("nNovoNome");
    client.request("textDocument/rename", rename);
    let mut typed = at.clone();
    typed["ch"] = json!("}");
    typed["options"] = json!({ "tabSize": 4, "insertSpaces": true });
    client.request("textDocument/onTypeFormatting", typed);

    let range = json!({ "start": position, "end": range_end });
    client.request(
        "textDocument/codeAction",
        json!({ "textDocument": document, "range": range,
                "context": { "diagnostics": [] } }),
    );
    client.request(
        "textDocument/rangeFormatting",
        json!({ "textDocument": document, "range": range,
                "options": { "tabSize": 2, "insertSpaces": false } }),
    );
    client.request(
        "textDocument/selectionRange",
        json!({ "textDocument": document, "positions": [position] }),
    );
    let whole = json!({ "start": { "line": 0, "character": 0 },
                        "end": { "line": lines, "character": 0 } });
    client.request(
        "textDocument/inlayHint",
        json!({ "textDocument": document, "range": whole }),
    );
    let lenses = client.request("textDocument/codeLens", json!({ "textDocument": document }));
    for lens in lenses
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .take(3)
    {
        client.request("codeLens/resolve", lens);
    }
    for method in [
        "textDocument/semanticTokens/full",
        "textDocument/foldingRange",
        "textDocument/documentSymbol",
        "textDocument/documentLink",
    ] {
        client.request(method, json!({ "textDocument": document }));
    }
    client.request(
        "textDocument/formatting",
        json!({ "textDocument": document, "options": { "tabSize": 4, "insertSpaces": true } }),
    );
    client.notify("textDocument/didClose", json!({ "textDocument": document }));
});
