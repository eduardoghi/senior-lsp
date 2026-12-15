//! Diagnósticos das regras da pasta inteira, sem abrir cada arquivo.
//!
//! Ligado pela opção `analisar_pasta`. Ao iniciar, o servidor procura nas pastas do workspace os
//! `Rule.txt` e os JSON de `Modelos`, analisa cada um como está no disco e publica os
//! diagnósticos. Fica desligado por padrão porque no Claude Code os diagnósticos entram na
//! conversa, e milhares de arquivos encheriam o contexto.

use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};

use lsp_types::{Location, Position, Range, Uri};
use text_size::TextRange;

use super::documents::{Documents, is_report, is_report_rule, is_rule};
use super::{Result, Server};

/// Indicador de progresso da análise da pasta no editor, pelo `window/workDoneProgress/create` e
/// pelo `$/progress`. A porcentagem só é mandada quando muda, então são no máximo cem avisos.
struct Progress<'a> {
    out: super::output::Output<'a>,
    token: lsp_types::NumberOrString,
    total: usize,
    done: usize,
    shown: usize,
}

impl<'a> Progress<'a> {
    /// Começa o indicador, quando o editor aceita (`enabled`) e há arquivo para ler.
    fn begin(
        out: super::output::Output<'a>,
        enabled: bool,
        total: usize,
    ) -> Result<Option<Progress<'a>>> {
        use std::sync::atomic::{AtomicU32, Ordering};
        static RUNS: AtomicU32 = AtomicU32::new(0);
        if !enabled || total == 0 {
            return Ok(None);
        }
        let run = RUNS.fetch_add(1, Ordering::Relaxed);
        let name = format!("senior-lsp/analisar-pasta/{run}");
        let token = lsp_types::NumberOrString::String(name.clone());
        let id = lsp_server::RequestId::from(name);
        out.request(
            id,
            "window/workDoneProgress/create",
            &lsp_types::WorkDoneProgressCreateParams {
                token: token.clone(),
            },
        )?;
        let progress = Progress {
            out,
            token,
            total,
            done: 0,
            shown: 0,
        };
        progress.send(lsp_types::WorkDoneProgress::Begin(
            lsp_types::WorkDoneProgressBegin {
                title: "Analisando as regras da pasta".to_owned(),
                cancellable: Some(false),
                message: Some(format!("0 de {total}")),
                percentage: Some(0),
            },
        ))?;
        Ok(Some(progress))
    }

    fn step(&mut self, files: usize) -> Result<()> {
        self.done = (self.done + files).min(self.total);
        let percentage = self.done * 100 / self.total;
        if percentage == self.shown {
            return Ok(());
        }
        self.shown = percentage;
        self.send(lsp_types::WorkDoneProgress::Report(
            lsp_types::WorkDoneProgressReport {
                cancellable: Some(false),
                message: Some(format!("{} de {}", self.done, self.total)),
                percentage: Some(percentage as u32),
            },
        ))
    }

    fn end(self) -> Result<()> {
        self.send(lsp_types::WorkDoneProgress::End(
            lsp_types::WorkDoneProgressEnd {
                message: Some(format!("{} arquivos analisados", self.total)),
            },
        ))
    }

    fn send(&self, value: lsp_types::WorkDoneProgress) -> Result<()> {
        let params = lsp_types::ProgressParams {
            token: self.token.clone(),
            value: lsp_types::ProgressParamsValue::WorkDone(value),
        };
        self.out.notify("$/progress", &params)
    }
}

/// Pastas que nunca têm regra e só custam tempo.
const SKIPPED: [&str; 4] = [".git", "node_modules", "target", ".vscode"];

/// O que uma thread analisa de uma vez. As regras de um mesmo formulário SGI vão juntas, porque
/// cada thread monta o formulário no próprio cache, e as de um modelo também, porque o modelo é
/// montado uma vez para todos os arquivos dele.
pub(super) enum Work {
    Rules(Vec<RuleFile>),
    Model(Vec<ModelFile>),
}

impl Work {
    /// Quantos arquivos da lista contam no progresso.
    pub(super) fn files(&self) -> usize {
        match self {
            Work::Rules(rules) => rules.len(),
            Work::Model(files) => files.len(),
        }
    }
}

/// Regra do disco com o que vem do estado de quem pede a análise, que as threads não acessam.
pub(super) struct RuleFile {
    path: PathBuf,
    /// `None` quando o arquivo não é analisado, como o que não vira URI. Ele só conta no progresso.
    uri: Option<Uri>,
    context: crate::builtins::Context,
    levels: super::config::Levels,
    /// Aberto no editor, quando vale o texto de lá.
    open: bool,
}

/// Arquivo de um modelo de relatório, JSON ou regra separada.
pub(super) struct ModelFile {
    path: PathBuf,
    uri: Option<Uri>,
    levels: super::config::Levels,
    open: bool,
}

/// O resultado de um arquivo analisado.
pub(super) struct Analyzed {
    pub(super) uri: Uri,
    /// Definições para o índice de símbolos, com o caminho do arquivo, quando foram pedidas.
    symbols: Option<(PathBuf, super::workspace_symbols::File)>,
    pub(super) diagnostics: Option<Vec<lsp_types::Diagnostic>>,
}

/// O que aconteceu com um arquivo da análise em lote.
pub(super) enum Outcome {
    Analyzed(Analyzed),
    /// Aberto no editor, onde vale o texto de lá, ou fora da análise, como o que não vira URI.
    Skipped,
    /// O arquivo não pôde ser lido ou decodificado. O servidor deixa de lado, como um arquivo que
    /// sumiu, e a checagem pela linha de comando acusa.
    Unreadable(String),
    /// Pânico ou erro na análise.
    Failed(String),
}

/// Um arquivo da análise em lote e o que aconteceu com ele.
pub(super) struct FileResult {
    pub(super) path: PathBuf,
    pub(super) uri: Option<Uri>,
    pub(super) outcome: Outcome,
    /// Arquivos do contexto, como as outras regras do formulário, que não puderam ser lidos na
    /// análise deste. O servidor segue sem eles, e a checagem pela linha de comando acusa.
    pub(super) auxiliary: Vec<crate::auxiliary::Failure>,
}

/// Roda a análise de um arquivo segurando o pânico e o erro dela, para um arquivo que o servidor não
/// entende não parar a análise dos outros.
fn isolated<T>(analyze: impl FnOnce() -> Result<T>) -> std::result::Result<T, String> {
    match std::panic::catch_unwind(AssertUnwindSafe(analyze)) {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(error)) => Err(error.to_string()),
        Err(panic) => Err(format!(
            "erro interno do senior-lsp: {}",
            super::panic_message(&*panic)
        )),
    }
}

/// O resultado de [`isolated`], com a falha como [`Outcome::Failed`].
fn outcome(result: std::result::Result<Outcome, String>) -> Outcome {
    result.unwrap_or_else(Outcome::Failed)
}

/// Analisa uma regra do disco.
fn analyze_rule_file(
    rule: &RuleFile,
    encoding: crate::line_index::ColumnEncoding,
    symbols: bool,
) -> Result<Outcome> {
    let Some(uri) = rule.uri.as_ref().filter(|_| !rule.open) else {
        return Ok(Outcome::Skipped);
    };
    let text = match read_text(&rule.path, true) {
        Ok(text) => text,
        Err(reason) => return Ok(Outcome::Unreadable(reason)),
    };
    #[cfg(test)]
    if text.contains(super::tests::PANIC) {
        panic!("pânico de teste");
    }
    let mut documents = Documents::for_erp_version(rule.levels.erp_version());
    documents.set(uri.clone(), text, 0, rule.context)?;
    Ok(Outcome::Analyzed(analyzed(
        &documents,
        uri,
        &rule.path,
        &rule.levels,
        encoding,
        symbols,
    )))
}

/// Os diagnósticos do documento e, quando pedidas e é uma regra em texto, as definições dela.
fn analyzed(
    documents: &Documents,
    uri: &Uri,
    path: &Path,
    levels: &super::config::Levels,
    encoding: crate::line_index::ColumnEncoding,
    symbols: bool,
) -> Analyzed {
    let symbols = documents.get(uri).filter(|_| symbols).map(|doc| {
        let file = super::workspace_symbols::File::new(
            path,
            &doc.text,
            &doc.symbols,
            &doc.index,
            encoding,
        );
        (path.to_path_buf(), file)
    });
    Analyzed {
        uri: uri.clone(),
        symbols,
        diagnostics: super::document_diagnostics(documents, uri, levels, encoding)
            .map(|(diagnostics, _)| diagnostics),
    }
}

/// Um JSON ou uma regra separada de um modelo já montado.
fn analyze_model_file(
    file: &ModelFile,
    uri: &Uri,
    model: &crate::report::Model,
    inherited: &std::sync::Arc<crate::form::Inherited>,
    encoding: crate::line_index::ColumnEncoding,
    symbols: bool,
) -> Result<Outcome> {
    let path = &file.path;
    let mut documents = Documents::for_erp_version(file.levels.erp_version());
    if is_report_rule(uri) {
        let text = match read_text(path, true) {
            Ok(text) => text,
            Err(reason) => return Ok(Outcome::Unreadable(reason)),
        };
        let context = crate::builtins::Context::Report;
        documents.set_with(uri.clone(), text, 0, context, inherited.clone())?;
    } else {
        // O modelo já leu e decodificou todos os JSON da pasta.
        let known = model.texts.iter().find(|(p, _)| p == path);
        let json = match known.map(|(_, text)| text.clone()) {
            Some(json) => json,
            None => match read_text(path, false) {
                Ok(json) => json.into(),
                Err(reason) => return Ok(Outcome::Unreadable(reason)),
            },
        };
        documents.set_report_in(uri.clone(), json, 0, model, inherited.clone())?;
    }
    Ok(Outcome::Analyzed(analyzed(
        &documents,
        uri,
        path,
        &file.levels,
        encoding,
        symbols,
    )))
}

/// Os JSON e as regras separadas de um modelo, com o modelo montado uma vez a partir do primeiro
/// arquivo que pode ser lido. Se o modelo não puder ser montado, todos os arquivos dele ficam de
/// fora.
fn analyze_model(
    files: &[ModelFile],
    encoding: crate::line_index::ColumnEncoding,
    symbols: bool,
    results: &mut Vec<FileResult>,
) {
    // O arquivo aberto no editor também serve para montar o modelo, que lê do disco os outros
    // arquivos dele do mesmo jeito.
    let mut unreadable = Vec::new();
    let mut first = None;
    for file in files.iter().filter(|f| f.uri.is_some()) {
        match read_text(&file.path, false) {
            Ok(text) => {
                first = Some((file, text));
                break;
            }
            Err(reason) => unreadable.push((file, reason)),
        }
    }
    let result = |file: &ModelFile, outcome, auxiliary| FileResult {
        path: file.path.clone(),
        uri: file.uri.clone(),
        outcome,
        auxiliary,
    };
    // O que falhou na montagem do modelo vale para todos os arquivos dele.
    let (built, model_failures) = crate::auxiliary::collecting(|| {
        first.map(|(file, json)| {
            isolated(|| {
                #[cfg(test)]
                if json.contains(super::tests::PANIC) {
                    panic!("pânico de teste");
                }
                // Os outros arquivos do modelo têm a sintaxe conferida na leitura, e este já foi lido.
                if file.uri.as_ref().is_some_and(|uri| !is_report_rule(uri)) {
                    crate::auxiliary::json_syntax(&file.path, &json);
                }
                let model = crate::report::model_uncached(&file.path, &json);
                let inherited = super::documents::model_inherited(&model);
                Ok((model, inherited))
            })
        })
    });
    for file in files {
        let (outcome, mut auxiliary) = crate::auxiliary::collecting(|| {
            if let Some((_, reason)) = unreadable.iter().find(|(f, _)| std::ptr::eq(*f, file)) {
                Outcome::Unreadable(reason.clone())
            } else if let Some(uri) = file.uri.as_ref().filter(|_| !file.open) {
                match &built {
                    Some(Ok((model, inherited))) => outcome(isolated(|| {
                        analyze_model_file(file, uri, model, inherited, encoding, symbols)
                    })),
                    Some(Err(message)) => Outcome::Failed(message.clone()),
                    // Nenhum arquivo do modelo pôde ser lido, e todos já estão em `unreadable`.
                    None => Outcome::Skipped,
                }
            } else {
                Outcome::Skipped
            }
        });
        // A checagem pela linha de comando mostra cada arquivo uma vez, mesmo repetido aqui.
        auxiliary.extend(model_failures.iter().cloned());
        results.push(result(file, outcome, auxiliary));
    }
}

/// Cada arquivo do trabalho como [`Outcome::Failed`], com a mensagem.
fn failed_work(work: &Work, message: &str) -> Vec<FileResult> {
    let files: Vec<(&PathBuf, &Option<Uri>)> = match work {
        Work::Rules(rules) => rules.iter().map(|r| (&r.path, &r.uri)).collect(),
        Work::Model(files) => files.iter().map(|f| (&f.path, &f.uri)).collect(),
    };
    files
        .into_iter()
        .map(|(path, uri)| FileResult {
            path: path.clone(),
            uri: uri.clone(),
            outcome: Outcome::Failed(message.to_owned()),
            auxiliary: Vec::new(),
        })
        .collect()
}

/// Analisa os arquivos do trabalho, na ordem. O arquivo que dá pânico ou erro sai como
/// [`Outcome::Failed`], e os outros seguem.
fn analyze_work(
    work: &Work,
    encoding: crate::line_index::ColumnEncoding,
    symbols: bool,
) -> Vec<FileResult> {
    #[cfg(test)]
    if let Work::Rules(rules) = work
        && rules.iter().any(|r| r.path.ends_with(tests::PANIC_OUTSIDE))
    {
        panic!("pânico de teste fora do isolamento");
    }
    let mut results = Vec::new();
    match work {
        Work::Rules(rules) => {
            for rule in rules {
                let (outcome, auxiliary) = crate::auxiliary::collecting(|| {
                    outcome(isolated(|| analyze_rule_file(rule, encoding, symbols)))
                });
                results.push(FileResult {
                    path: rule.path.clone(),
                    uri: rule.uri.clone(),
                    outcome,
                    auxiliary,
                });
            }
        }
        Work::Model(files) => analyze_model(files, encoding, symbols, &mut results),
    }
    results
}

/// Devolve ao sistema a memória livre dos heaps que o malloc do glibc criou para as threads da
/// análise. Eles continuam com as páginas dos documentos já soltos depois que as threads terminam,
/// uns 30 MB no corpus de 1.400 regras. No Windows o heap é um só e não há o que fazer.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn release_free_memory() {
    unsafe extern "C" {
        fn malloc_trim(pad: usize) -> std::ffi::c_int;
    }
    // SAFETY: a função do glibc só devolve páginas livres, e pode ser chamada de qualquer thread.
    unsafe {
        malloc_trim(0);
    }
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn release_free_memory() {}

/// Regras fora de formulário SGI que vão juntas para uma thread, para o custo de passar o
/// resultado entre as threads não pesar nas regras pequenas.
const RULES_PER_WORK: usize = 8;

/// Threads da análise da pasta no servidor. A máquina de quem usa o editor está fazendo outras
/// coisas.
const MAX_THREADS: usize = 4;

/// O que a divisão dos arquivos em trabalhos pergunta a quem pede a análise, o servidor ou a
/// checagem pela linha de comando.
pub(super) trait Plan {
    /// Contexto e níveis do arquivo analisado como regra, ou `None` quando ele não é analisado.
    fn rule(&self, uri: &Uri) -> Option<(crate::builtins::Context, super::config::Levels)>;
    /// Níveis de um arquivo de modelo de relatório.
    fn model_levels(&self, uri: &Uri) -> super::config::Levels;
    /// Aberto no editor, quando vale o texto de lá e o arquivo fica fora da análise.
    fn open(&self, uri: &Uri) -> bool;
}

/// Divide os arquivos em trabalhos para as threads. As regras de um formulário SGI vão juntas, e os
/// modelos vão para o fim, um trabalho por modelo.
pub(super) fn plan_work(files: Vec<PathBuf>, plan: &impl Plan) -> Vec<Work> {
    let mut work = Vec::new();
    let mut rules: Vec<RuleFile> = Vec::new();
    let mut group: Option<PathBuf> = None;
    // Os JSON de um modelo dependem uns dos outros. Montar o modelo uma vez por pasta evita
    // reler a pasta inteira para cada JSON, que num repositório com milhares de modelos
    // levava dezenas de segundos.
    let mut models: std::collections::BTreeMap<PathBuf, Vec<ModelFile>> = Default::default();
    for path in files {
        let uri = crate::form::uri_from_path(&path).parse::<Uri>().ok();
        // A regra separada fica em `regras`, um nível abaixo da pasta do modelo.
        let model_dir = match &uri {
            Some(uri) if is_report(uri) => path.parent(),
            Some(uri) if is_report_rule(uri) => path.parent().and_then(|p| p.parent()),
            _ => None,
        };
        // O arquivo de modelo só conta quando o modelo dele é analisado.
        if let Some(dir) = model_dir {
            let uri = uri.expect("só um URI dá a pasta do modelo");
            let file = ModelFile {
                open: plan.open(&uri),
                levels: plan.model_levels(&uri),
                path: path.clone(),
                uri: Some(uri),
            };
            models.entry(dir.to_path_buf()).or_default().push(file);
            continue;
        }
        let form = crate::form::form_dir(&path);
        let full = form.is_none() && rules.len() >= RULES_PER_WORK;
        if !rules.is_empty() && (form != group || full) {
            work.push(Work::Rules(std::mem::take(&mut rules)));
        }
        group = form;
        // O arquivo que não é analisado, ou não vira URI, só conta no progresso.
        let rule = uri.and_then(|uri| plan.rule(&uri).map(|settings| (uri, settings)));
        rules.push(match rule {
            Some((uri, (context, levels))) => RuleFile {
                open: plan.open(&uri),
                context,
                levels,
                path,
                uri: Some(uri),
            },
            None => RuleFile {
                open: false,
                context: crate::builtins::Context::Rule,
                levels: Default::default(),
                path,
                uri: None,
            },
        });
    }
    if !rules.is_empty() {
        work.push(Work::Rules(rules));
    }
    work.extend(models.into_values().map(Work::Model));
    work
}

/// Analisa os trabalhos em até `threads` threads, com o índice de símbolos quando `symbols`. A
/// leitura, a análise e a validação de cada arquivo rodam nas threads, e `done` recebe os
/// resultados de cada trabalho nesta, na ordem dos trabalhos. Eles chegam fora de ordem e esperam
/// aqui até chegar a vez deles.
pub(super) fn analyze_in_threads(
    work: &[Work],
    encoding: crate::line_index::ColumnEncoding,
    threads: usize,
    symbols: bool,
    mut done: impl FnMut(usize, Vec<FileResult>) -> Result<()>,
) -> Result<()> {
    let next = std::sync::atomic::AtomicUsize::new(0);
    let outcome = std::thread::scope(|scope| -> Result<()> {
        let (sender, receiver) = std::sync::mpsc::channel::<(usize, Vec<FileResult>)>();
        let next = &next;
        let worker = move |sender: std::sync::mpsc::Sender<_>| {
            use std::sync::atomic::Ordering::Relaxed;
            loop {
                let i = next.fetch_add(1, Relaxed);
                let Some(item) = work.get(i) else {
                    return;
                };
                // O pânico fora do isolamento de cada arquivo perde só este trabalho, e a thread
                // segue com os outros.
                let results = std::panic::catch_unwind(AssertUnwindSafe(|| {
                    analyze_work(item, encoding, symbols)
                }))
                .unwrap_or_else(|panic| {
                    let message = format!(
                        "erro interno do senior-lsp: {}",
                        super::panic_message(&*panic)
                    );
                    failed_work(item, &message)
                });
                if sender.send((i, results)).is_err() {
                    return;
                }
            }
        };
        let handles: Vec<_> = (0..threads.max(1))
            .filter_map(|_| {
                let sender = sender.clone();
                // A pilha da thread principal no Linux, porque a análise desce uma chamada
                // por nível da árvore e do SQL.
                std::thread::Builder::new()
                    .stack_size(8 << 20)
                    .spawn_scoped(scope, move || worker(sender))
                    .ok()
            })
            .collect();
        // Sem thread, a análise roda inteira nesta antes de entregar.
        if handles.is_empty() {
            worker(sender.clone());
        }
        drop(sender);
        let mut delivered = Ok(());
        let mut waiting = std::collections::BTreeMap::new();
        let mut turn = 0;
        for (i, results) in receiver {
            waiting.insert(i, results);
            while let Some(results) = waiting.remove(&turn) {
                if delivered.is_ok() {
                    delivered = done(turn, results);
                }
                turn += 1;
            }
        }
        // O trabalho que nenhuma thread entregou, como o de uma thread que terminou antes da hora,
        // sai como falha de cada arquivo, na ordem, para nenhum arquivo ficar sem resultado.
        for (turn, item) in work.iter().enumerate().skip(turn) {
            let results = waiting
                .remove(&turn)
                .unwrap_or_else(|| failed_work(item, "a análise terminou sem resultado"));
            if delivered.is_ok() {
                delivered = done(turn, results);
            }
        }
        // O fim do `scope` não espera os destrutores das variáveis de cada thread, como o cache
        // de SQL, e o `join` espera. Sem ele, a memória deles ainda não está livre no trim. A
        // thread que deu pânico já teve os trabalhos dela entregues como falha acima.
        for handle in handles {
            let _ = handle.join();
        }
        delivered
    });
    release_free_memory();
    outcome
}

impl Plan for Server<'_> {
    fn rule(&self, uri: &Uri) -> Option<(crate::builtins::Context, super::config::Levels)> {
        is_rule(uri).then(|| (self.rule_context(uri), self.levels_of(uri)))
    }

    fn model_levels(&self, uri: &Uri) -> super::config::Levels {
        self.levels_of(uri)
    }

    fn open(&self, uri: &Uri) -> bool {
        self.documents.report(uri).is_some() || self.documents.get(uri).is_some()
    }
}

impl Server<'_> {
    /// Analisa todas as regras das pastas do workspace, publicando os diagnósticos e guardando as
    /// definições no índice de símbolos na ordem em que os arquivos foram achados.
    pub(super) fn analyze_workspace(&mut self) -> Result<()> {
        if !self.analyze_folders {
            return Ok(());
        }
        let mut files = Vec::new();
        for folder in &self.folders {
            collect(folder, &mut files, &mut Vec::new());
        }
        let mut progress = Progress::begin(self.out, self.progress, files.len())?;
        let work = plan_work(files, &*self);
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get().min(MAX_THREADS));
        analyze_in_threads(&work, self.encoding, threads, true, |turn, results| {
            for result in results {
                match result.outcome {
                    Outcome::Analyzed(analyzed) => self.apply(analyzed, false)?,
                    Outcome::Failed(message) => self.skip(result.path, result.uri, message)?,
                    Outcome::Skipped | Outcome::Unreadable(_) => {}
                }
            }
            if let Some(p) = &mut progress {
                p.step(work[turn].files())?;
            }
            Ok(())
        })?;
        if let Some(p) = progress {
            p.end()?;
        }
        // As regras foram lidas e analisadas, e as definições delas já estão no índice.
        self.index.set_loaded();
        Ok(())
    }

    /// Guarda as definições do arquivo analisado no índice e publica os diagnósticos.
    /// `publish_empty` publica também a lista vazia, para limpar o que o editor mostrava antes.
    fn apply(&mut self, analyzed: Analyzed, publish_empty: bool) -> Result<()> {
        if let Some((path, file)) = analyzed.symbols {
            self.index.insert_file(path, file);
        }
        if let Some(diagnostics) = analyzed.diagnostics
            && (publish_empty
                || !diagnostics.is_empty()
                || self.published.borrow().contains(&analyzed.uri))
        {
            self.send_diagnostics(analyzed.uri, diagnostics, None)?;
        }
        Ok(())
    }

    /// Arquivo que ficou de fora da análise. As definições e os diagnósticos de uma análise
    /// anterior dele não valem mais e saem, e a falha vai para o log do editor.
    fn skip(&mut self, path: PathBuf, uri: Option<Uri>, message: String) -> Result<()> {
        self.index.remove(&path);
        if let Some(uri) = uri
            && self.published.borrow().contains(&uri)
        {
            self.send_diagnostics(uri, Vec::new(), None)?;
        }
        let message = format!(
            "senior-lsp: {} ficou fora da análise da pasta ({message}).",
            path.display(),
        );
        eprintln!("{message}");
        let params = lsp_types::LogMessageParams {
            typ: lsp_types::MessageType::WARNING,
            message,
        };
        self.out.notify("window/logMessage", &params)
    }

    /// Publica o resultado de um arquivo do disco analisado fora das threads, ou tira ele da
    /// análise com o [`Server::skip`].
    fn settle(&mut self, outcome: Outcome, path: &Path, uri: &Uri) -> Result<()> {
        match outcome {
            Outcome::Analyzed(analyzed) => self.apply(analyzed, true),
            Outcome::Skipped | Outcome::Unreadable(_) => Ok(()),
            Outcome::Failed(message) => self.skip(path.to_path_buf(), Some(uri.clone()), message),
        }
    }

    /// Regra lida do disco, publicando também a lista vazia, para limpar o que o editor mostrava
    /// antes.
    fn analyze_rule(&mut self, path: &Path, uri: &Uri) -> Result<()> {
        let rule = RuleFile {
            path: path.to_path_buf(),
            uri: Some(uri.clone()),
            context: self.rule_context(uri),
            levels: self.levels_of(uri),
            open: self.documents.get(uri).is_some(),
        };
        let result = outcome(isolated(|| analyze_rule_file(&rule, self.encoding, true)));
        self.settle(result, path, uri)
    }

    /// Analisa o arquivo como está no disco e publica, a não ser que ele esteja aberto, quando
    /// vale o texto do editor.
    pub(super) fn analyze_disk(&mut self, path: &Path) -> Result<()> {
        let Ok(uri) = crate::form::uri_from_path(path).parse::<Uri>() else {
            return Ok(());
        };
        if self.documents.get(&uri).is_some() || self.documents.report(&uri).is_some() {
            return Ok(());
        }
        if is_report(&uri) {
            let levels = self.levels_of(&uri);
            let result = outcome(isolated(|| {
                let json = match read_text(path, false) {
                    Ok(json) => json,
                    Err(reason) => return Ok(Outcome::Unreadable(reason)),
                };
                let mut documents = Documents::default();
                documents.set_report(uri.clone(), json, 0)?;
                Ok(Outcome::Analyzed(analyzed(
                    &documents,
                    &uri,
                    path,
                    &levels,
                    self.encoding,
                    true,
                )))
            }));
            self.settle(result, path, &uri)
        } else if is_rule(&uri) || is_report_rule(&uri) {
            self.analyze_rule(path, &uri)
        } else {
            Ok(())
        }
    }

    /// Arquivo do disco que entra na análise da pasta.
    pub(super) fn analyzes(&self, path: &Path) -> bool {
        self.analyze_folders
            && crate::form::uri_from_path(path)
                .parse::<Uri>()
                .is_ok_and(|u| is_rule(&u) || is_report(&u) || is_report_rule(&u))
    }
}

impl Server<'_> {
    /// Onde o campo do dicionário aparece nas regras das pastas do workspace e nos documentos
    /// abertos, no código e nos textos de SQL (veja o [`super::sql::field_occurrences`]). O
    /// documento aberto vale como está no editor. Nos JSON de modelo, a busca é nas regras de
    /// cada JSON, e a posição volta para o JSON. Os arquivos que não citam o nome do campo nem
    /// são analisados.
    pub(super) fn field_references(&self, table: &str, field: &str) -> Vec<Location> {
        let mut files = Vec::new();
        for folder in &self.folders {
            collect(folder, &mut files, &mut Vec::new());
        }
        for uri in self.documents.uris() {
            files.extend(crate::form::path_from_uri(uri.as_str()));
        }
        files.sort();
        files.dedup();
        let mut out = Vec::new();
        for path in files {
            let Ok(uri) = crate::form::uri_from_path(&path).parse::<Uri>() else {
                continue;
            };
            let json = is_report(&uri);
            let text = match (self.documents.report(&uri), self.documents.get(&uri)) {
                (Some(report), _) => Some(report.json.to_string()),
                (_, Some(doc)) => Some(doc.text.clone()),
                _ if json => read(&path, false),
                _ if is_rule(&uri) || is_report_rule(&uri) => read(&path, true),
                _ => None,
            };
            let Some(text) = text.filter(|t| contains_ignore_case(t, field)) else {
                continue;
            };
            let ranges: Vec<TextRange> = if json {
                crate::report::extract(&text)
                    .iter()
                    .flat_map(|rule| {
                        super::sql::field_occurrences(&rule.text, table, field)
                            .into_iter()
                            .map(|r| rule.range_to_json(r))
                    })
                    .collect()
            } else {
                super::sql::field_occurrences(&text, table, field)
            };
            if ranges.is_empty() {
                continue;
            }
            let index = crate::line_index::LineIndex::new(&text);
            let position = |offset| {
                let lc = index.line_col(&text, offset, self.encoding);
                Position::new(lc.line, lc.col)
            };
            for range in ranges {
                let range = Range::new(position(range.start()), position(range.end()));
                out.push(Location::new(uri.clone(), range));
            }
        }
        out
    }
}

/// Diz se `text` tem `needle` sem diferença de caixa. O nome é ASCII, e a busca começa pela
/// primeira letra, nas duas caixas.
fn contains_ignore_case(text: &str, needle: &str) -> bool {
    let (bytes, needle) = (text.as_bytes(), needle.as_bytes());
    let Some(&first) = needle.first() else {
        return false;
    };
    memchr::memchr2_iter(
        first.to_ascii_lowercase(),
        first.to_ascii_uppercase(),
        bytes,
    )
    .any(|at| {
        bytes
            .get(at..at + needle.len())
            .is_some_and(|candidate| candidate.eq_ignore_ascii_case(needle))
    })
}

/// Regras e JSON de modelo abaixo de `dir`. A pasta que não pôde ser lida vai para `errors`, com
/// a razão, e as pastas dela ficam de fora.
pub(super) fn collect(dir: &Path, files: &mut Vec<PathBuf>, errors: &mut Vec<(PathBuf, String)>) {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) => {
            errors.push((dir.to_path_buf(), e.to_string()));
            return;
        }
    };
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(e) => {
                errors.push((dir.to_path_buf(), e.to_string()));
                continue;
            }
        };
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        match entry.file_type() {
            Ok(t) if t.is_dir() => {
                if !SKIPPED.iter().any(|s| name.eq_ignore_ascii_case(s)) {
                    collect(&path, files, errors);
                }
            }
            Ok(t) if t.is_file() => {
                let candidate = name.eq_ignore_ascii_case("rule.txt")
                    || name.to_ascii_lowercase().ends_with(".json")
                    || crate::report::is_rule_file(&path);
                if candidate {
                    files.push(path);
                }
            }
            Ok(_) => {}
            Err(e) => errors.push((path, e.to_string())),
        }
    }
}

/// Texto do arquivo. As regras vêm em cp1252, como o gerenciador de artefatos exporta. O JSON
/// é lido em UTF-8 e, se não for, em cp1252.
pub(super) fn read(path: &Path, rule: bool) -> Option<String> {
    read_text(path, rule).ok()
}

/// Como o [`read`], com a razão quando o arquivo não pôde ser lido ou decodificado.
pub(super) fn read_text(path: &Path, rule: bool) -> std::result::Result<String, String> {
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    let decoded = if rule {
        crate::cp1252::decode(&bytes)
    } else {
        match String::from_utf8(bytes) {
            Ok(text) => return Ok(text),
            Err(e) => crate::cp1252::decode(e.as_bytes()),
        }
    };
    decoded.ok_or_else(|| "o texto tem bytes que o cp1252 não usa".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Nome de arquivo que faz a análise do trabalho dar pânico fora do isolamento de cada arquivo.
    pub(super) const PANIC_OUTSIDE: &str = "panico-fora-do-isolamento.txt";

    fn rule(path: &str) -> RuleFile {
        let path = std::env::temp_dir()
            .join("senior-lsp-sem-arquivo")
            .join(path);
        RuleFile {
            uri: crate::form::uri_from_path(&path).parse().ok(),
            path,
            context: crate::builtins::Context::Rule,
            levels: Default::default(),
            open: false,
        }
    }

    struct TestPlan;

    impl Plan for TestPlan {
        fn rule(
            &self,
            _: &Uri,
        ) -> Option<(crate::builtins::Context, super::super::config::Levels)> {
            Some((crate::builtins::Context::Rule, Default::default()))
        }

        fn model_levels(&self, _: &Uri) -> super::super::config::Levels {
            Default::default()
        }

        fn open(&self, _: &Uri) -> bool {
            false
        }
    }

    #[test]
    fn trabalhos_por_formulario_por_lote_e_por_modelo() {
        let base = std::env::temp_dir().join("senior-lsp-plano");
        let regra = |n: usize| format!("Regras/R{n}/Rule.txt");
        let mut files: Vec<String> = (1..=3).map(regra).collect();
        files.extend([
            "Formulários SGI/interface/F1/rule.txt".to_owned(),
            "Formulários SGI/interface/F1/actions/A1/rule.txt".to_owned(),
            "Formulários SGI/interface/F2/rule.txt".to_owned(),
        ]);
        files.extend((4..=12).map(regra));
        files.extend([
            "Modelos/M2.GER/A.json".to_owned(),
            "Modelos/M1.GER/A.json".to_owned(),
            "Modelos/M1.GER/regras/A.B.SOnPrint.txt".to_owned(),
        ]);
        let work = plan_work(files.iter().map(|f| base.join(f)).collect(), &TestPlan);
        let names: Vec<Vec<String>> = work
            .iter()
            .map(|w| {
                let paths: Vec<&PathBuf> = match w {
                    Work::Rules(rules) => rules.iter().map(|r| &r.path).collect(),
                    Work::Model(files) => files.iter().map(|f| &f.path).collect(),
                };
                paths
                    .into_iter()
                    .map(|p| {
                        p.strip_prefix(&base)
                            .unwrap()
                            .to_string_lossy()
                            .replace('\\', "/")
                    })
                    .collect()
            })
            .collect();
        let expected: Vec<Vec<String>> = vec![
            (1..=3).map(regra).collect(),
            files[3..5].to_vec(),
            files[5..6].to_vec(),
            (4..=11).map(regra).collect(),
            vec![regra(12)],
            vec![files[16].clone(), files[17].clone()],
            vec![files[15].clone()],
        ];
        assert_eq!(names, expected);
    }

    #[test]
    fn todo_arquivo_tem_resultado_mesmo_com_panico_fora_do_isolamento() {
        let work = vec![
            Work::Rules(vec![rule("a/Rule.txt")]),
            Work::Rules(vec![rule("b/Rule.txt"), rule(PANIC_OUTSIDE)]),
            Work::Rules(vec![rule("c/Rule.txt")]),
        ];
        for threads in [1, 3] {
            let mut seen = Vec::new();
            analyze_in_threads(
                &work,
                crate::line_index::ColumnEncoding::Utf16,
                threads,
                false,
                |turn, results| {
                    for result in results {
                        let name = result
                            .path
                            .file_name()
                            .unwrap()
                            .to_string_lossy()
                            .into_owned();
                        let parent = result
                            .path
                            .parent()
                            .unwrap()
                            .file_name()
                            .unwrap()
                            .to_string_lossy()
                            .into_owned();
                        let kind = match result.outcome {
                            Outcome::Unreadable(_) => "ilegível",
                            Outcome::Failed(_) => "falhou",
                            Outcome::Analyzed(_) => "analisado",
                            Outcome::Skipped => "fora",
                        };
                        seen.push((turn, format!("{parent}/{name}"), kind));
                    }
                    Ok(())
                },
            )
            .unwrap();
            let expected = [
                (0, "a/Rule.txt".to_owned(), "ilegível"),
                (1, "b/Rule.txt".to_owned(), "falhou"),
                (
                    1,
                    format!("senior-lsp-sem-arquivo/{PANIC_OUTSIDE}"),
                    "falhou",
                ),
                (2, "c/Rule.txt".to_owned(), "ilegível"),
            ];
            assert_eq!(seen, expected, "{threads} threads");
        }
    }

    #[test]
    fn nome_no_texto_sem_diferenca_de_caixa() {
        assert!(contains_ignore_case("a = E070EMP.NomEmp;", "NOMEMP"));
        assert!(contains_ignore_case("nomemp", "NomEmp"));
        // A primeira letra aparece antes, mas o nome só no fim, cortado ou em lugar nenhum.
        assert!(contains_ignore_case("n x nomem NOMEMP", "nomemp"));
        assert!(!contains_ignore_case("n x NOMEM", "nomemp"));
        assert!(!contains_ignore_case("CodEmp", "NomEmp"));
        assert!(!contains_ignore_case("NomEmp", ""));
    }
}
