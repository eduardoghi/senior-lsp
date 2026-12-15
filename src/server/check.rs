//! Checagem das regras pela linha de comando, o `senior-lsp check`.
//!
//! Usa a mesma análise em lote da opção `analisar_pasta`, com os contextos, os dicionários, os
//! `senior-lsp.json` e as diretivas do servidor, e escreve os diagnósticos em texto, JSON ou
//! SARIF 2.1.0. Linha e coluna começam em 1, e a coluna conta caracteres.
//!
//! O código de saída é 0 sem diagnóstico no nível do `--falhar-em`, 1 com algum, e 2 quando a
//! checagem não rodou por inteiro, como com argumento inválido, caminho que não existe, pasta ou
//! arquivo que não pôde ser lido, inclusive os que montam o contexto de outro, dicionário que não
//! carregou, `senior-lsp.json` com problema, arquivo que ficou fora da análise ou saída que não
//! pôde ser escrita. O 2 vale mais que o 1.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsString;
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::process::ExitCode;

use lsp_types::{DiagnosticSeverity, NumberOrString, Uri};
use serde_json::{Value, json};

use super::config::{Configs, Levels};
use super::documents::{is_report, is_report_rule, is_rule};
use super::workspace::{FileResult, Outcome, Plan};
use crate::builtins::Context;
use crate::line_index::ColumnEncoding;

/// Onde fica a tabela dos códigos, citada no SARIF.
const DOCS_URL: &str = "https://github.com/eduardoghi/senior-lsp/blob/main/docs/diagnosticos.md";

const USAGE: &str = "\
uso: senior-lsp check [opções] [caminho...]

Confere as regras dos caminhos, arquivos ou pastas, como o editor confere. Sem caminho, confere a
pasta atual. Nas pastas entram os Rule.txt, os JSON dos modelos e as regras separadas dos modelos.

opções:
  --tbs <arquivo>          dicionário de produção (padrão: SENIOR_LSP_TBS_PRODUCAO)
  --tbs-teste <arquivo>    dicionário de teste (padrão: SENIOR_LSP_TBS_TESTE)
  --tipo <tipo>            tipo dos arquivos que não se chamam Rule.txt: comum, tela ou
                           relatorio (padrão: comum)
  --formato <formato>      texto, json ou sarif (padrão: texto)
  --nivel <nível>          nível mínimo mostrado: erro, aviso, info ou dica (padrão: aviso)
  --falhar-em <nível>      nível que faz sair com 1: erro ou aviso (padrão: erro)
  -h, --help               mostra esta ajuda

Sai com 0 sem diagnóstico no nível do --falhar-em, com 1 se houver algum e com 2 se a checagem
não rodou inteira. Mais em https://github.com/eduardoghi/senior-lsp/blob/main/docs/linha-de-comando.md
";

/// Nível de um diagnóstico, do menor para o maior.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Level {
    Hint,
    Info,
    Warning,
    Error,
}

impl Level {
    fn parse(name: &str) -> Option<Level> {
        Some(match name {
            "erro" => Level::Error,
            "aviso" => Level::Warning,
            "info" => Level::Info,
            "dica" => Level::Hint,
            _ => return None,
        })
    }

    fn name(self) -> &'static str {
        match self {
            Level::Error => "erro",
            Level::Warning => "aviso",
            Level::Info => "info",
            Level::Hint => "dica",
        }
    }

    fn of(severity: Option<DiagnosticSeverity>) -> Level {
        match severity {
            Some(DiagnosticSeverity::ERROR) => Level::Error,
            Some(DiagnosticSeverity::INFORMATION) => Level::Info,
            Some(DiagnosticSeverity::HINT) => Level::Hint,
            _ => Level::Warning,
        }
    }

    /// O nível no SARIF, que não tem dica.
    fn sarif(self) -> &'static str {
        match self {
            Level::Error => "error",
            Level::Warning => "warning",
            Level::Info | Level::Hint => "note",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Format {
    Text,
    Json,
    Sarif,
}

#[derive(Debug, PartialEq, Eq)]
struct Args {
    paths: Vec<PathBuf>,
    tbs: Option<PathBuf>,
    tbs_test: Option<PathBuf>,
    kind: Context,
    format: Format,
    show: Level,
    fail_on: Level,
}

#[derive(Debug, PartialEq, Eq)]
enum Parsed {
    Run(Args),
    Help,
}

/// Lê os argumentos depois do `check`. Cada opção aceita o valor no argumento seguinte ou depois
/// de `=`, e `--` termina as opções.
fn parse(args: &[OsString]) -> Result<Parsed, String> {
    let mut parsed = Args {
        paths: Vec::new(),
        tbs: None,
        tbs_test: None,
        kind: Context::Rule,
        format: Format::Text,
        show: Level::Warning,
        fail_on: Level::Error,
    };
    let mut rest = args.iter();
    let mut only_paths = false;
    while let Some(arg) = rest.next() {
        let text = arg.to_str();
        if only_paths || !text.is_some_and(|t| t.starts_with('-') && t != "-") {
            parsed.paths.push(PathBuf::from(arg));
            continue;
        }
        let text = text.unwrap_or_default();
        if text == "--" {
            only_paths = true;
            continue;
        }
        if text == "-h" || text == "--help" {
            return Ok(Parsed::Help);
        }
        let (name, inline) = match text.split_once('=') {
            Some((name, value)) => (name, Some(OsString::from(value))),
            None => (text, None),
        };
        let known = [
            "--tbs",
            "--tbs-teste",
            "--tipo",
            "--formato",
            "--nivel",
            "--falhar-em",
        ];
        if !known.contains(&name) {
            return Err(format!("opção desconhecida: {text}"));
        }
        let value = match inline.or_else(|| rest.next().cloned()) {
            Some(value) => value,
            None => return Err(format!("falta o valor de {name}")),
        };
        let word = || value.to_str().unwrap_or_default();
        let invalid = || format!("valor inválido em {name}: {}", value.to_string_lossy());
        match name {
            "--tbs" => parsed.tbs = Some(PathBuf::from(&value)),
            "--tbs-teste" => parsed.tbs_test = Some(PathBuf::from(&value)),
            "--tipo" => parsed.kind = super::kind::parse(word()).ok_or_else(invalid)?,
            "--formato" => {
                parsed.format = match word() {
                    "texto" => Format::Text,
                    "json" => Format::Json,
                    "sarif" => Format::Sarif,
                    _ => return Err(invalid()),
                }
            }
            "--nivel" => parsed.show = Level::parse(word()).ok_or_else(invalid)?,
            _ => {
                parsed.fail_on = match Level::parse(word()) {
                    Some(level @ (Level::Error | Level::Warning)) => level,
                    _ => return Err(invalid()),
                }
            }
        }
    }
    if parsed.paths.is_empty() {
        parsed.paths.push(PathBuf::from("."));
    }
    Ok(Parsed::Run(parsed))
}

/// `senior-lsp check`, com os argumentos depois dele.
pub fn run(args: &[OsString]) -> ExitCode {
    let args = match parse(args) {
        Ok(Parsed::Run(args)) => args,
        Ok(Parsed::Help) => {
            print!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Err(message) => {
            eprintln!("senior-lsp check: {message}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let cwd = match std::env::current_dir() {
        Ok(cwd) => cwd,
        Err(e) => {
            eprintln!("senior-lsp check: a pasta atual não pôde ser lida ({e})");
            return ExitCode::from(2);
        }
    };
    let report = check(&args, &cwd);
    let output = match args.format {
        Format::Text => text(&report, args.show),
        Format::Json => format!("{:#}\n", self::json(&report, args.show)),
        Format::Sarif => format!("{:#}\n", sarif(&report, args.show, &cwd)),
    };
    // A saída incompleta, como num disco cheio ou num `| head` que fechou antes, não passa por
    // sucesso.
    let mut stdout = std::io::stdout().lock();
    let written = stdout
        .write_all(output.as_bytes())
        .and_then(|()| stdout.flush());
    drop(stdout);
    let mut code = exit_code(&report, args.fail_on);
    if let Err(e) = written {
        eprintln!("senior-lsp check: a saída não pôde ser escrita ({e})");
        code = 2;
    }
    for problem in &report.problems {
        match &problem.path {
            Some(path) => eprintln!("senior-lsp check: {path}: {}", problem.message),
            None => eprintln!("senior-lsp check: {}", problem.message),
        }
    }
    eprintln!("{}", summary(&report));
    ExitCode::from(code)
}

/// O que impediu a checagem de rodar por inteiro.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Problem {
    path: Option<String>,
    message: String,
}

/// Posição a partir de 1, com a coluna em caracteres.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Position {
    line: u32,
    column: u32,
}

impl Position {
    fn of(position: lsp_types::Position) -> Position {
        Position {
            line: position.line + 1,
            column: position.character + 1,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Related {
    path: String,
    /// Caminho de verdade, para o URI do SARIF.
    file: Option<PathBuf>,
    start: Position,
    end: Position,
    message: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Diagnostic {
    start: Position,
    end: Position,
    level: Level,
    code: String,
    message: String,
    related: Vec<Related>,
}

#[derive(Debug)]
struct FileReport {
    /// Caminho como sai na saída, relativo à pasta atual quando está dentro dela.
    shown: String,
    path: PathBuf,
    diagnostics: Vec<Diagnostic>,
}

#[derive(Debug, Default)]
struct Report {
    /// Arquivos analisados, com ou sem diagnóstico, em ordem de caminho.
    files: Vec<FileReport>,
    problems: Vec<Problem>,
}

impl Report {
    fn count(&self, level: Level) -> usize {
        self.diagnostics().filter(|d| d.level == level).count()
    }

    fn diagnostics(&self) -> impl Iterator<Item = &Diagnostic> {
        self.files.iter().flat_map(|f| &f.diagnostics)
    }
}

fn exit_code(report: &Report, fail_on: Level) -> u8 {
    if !report.problems.is_empty() {
        2
    } else if report.diagnostics().any(|d| d.level >= fail_on) {
        1
    } else {
        0
    }
}

/// Caminho absoluto, sem os `.` e `..`, que o servidor vê como o editor mandaria.
fn absolute(cwd: &Path, path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in cwd.join(path).components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// O caminho como sai na saída, relativo à pasta atual quando está dentro dela.
fn shown(cwd: &Path, path: &Path) -> String {
    let relative = path.strip_prefix(cwd).unwrap_or(path);
    if relative.as_os_str().is_empty() {
        ".".to_owned()
    } else {
        relative.display().to_string()
    }
}

/// Níveis e contexto de cada arquivo, já lidos, para a divisão em trabalhos.
struct CheckPlan {
    levels: HashMap<String, Levels>,
    kind: Context,
}

impl Plan for CheckPlan {
    fn rule(&self, uri: &Uri) -> Option<(Context, Levels)> {
        let context = super::context_of(uri, None, self.kind);
        Some((context, self.model_levels(uri)))
    }

    fn model_levels(&self, uri: &Uri) -> Levels {
        self.levels.get(uri.as_str()).cloned().unwrap_or_default()
    }

    fn open(&self, _: &Uri) -> bool {
        false
    }
}

/// Os arquivos dos caminhos, sem repetir o mesmo arquivo, com os problemas de quem não pôde ser
/// lido. Da pasta entra o que a análise da pasta do servidor analisa. O arquivo citado direto
/// entra também quando é um texto que não se chama `Rule.txt`, que vale como regra do `--tipo`.
fn find_files(cwd: &Path, paths: &[PathBuf], problems: &mut Vec<Problem>) -> Vec<(PathBuf, Uri)> {
    let mut files = Vec::new();
    let mut seen = HashSet::new();
    let uri_of = |path: &Path| crate::form::uri_from_path(path).parse::<Uri>().ok();
    for given in paths {
        let path = absolute(cwd, given);
        let mut found = Vec::new();
        match std::fs::metadata(&path) {
            Err(e) => problems.push(Problem {
                path: Some(given.display().to_string()),
                message: format!("não pôde ser lido ({e})"),
            }),
            Ok(meta) if meta.is_dir() => {
                let mut errors = Vec::new();
                let mut inside = Vec::new();
                super::workspace::collect(&path, &mut inside, &mut errors);
                for (dir, error) in errors {
                    problems.push(Problem {
                        path: Some(shown(cwd, &dir)),
                        message: format!("não pôde ser lido ({error})"),
                    });
                }
                inside.sort();
                for file in inside {
                    match uri_of(&file) {
                        Some(uri) if is_rule(&uri) || is_report(&uri) || is_report_rule(&uri) => {
                            found.push((file, uri));
                        }
                        Some(_) => {}
                        None => problems.push(Problem {
                            path: Some(shown(cwd, &file)),
                            message: "o caminho não vira um URI".to_owned(),
                        }),
                    }
                }
            }
            Ok(_) => {
                let text = path
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("txt"));
                match uri_of(&path) {
                    Some(uri) if text || is_report(&uri) || is_report_rule(&uri) => {
                        found.push((path, uri));
                    }
                    _ => problems.push(Problem {
                        path: Some(given.display().to_string()),
                        message: "não é regra nem JSON de modelo de relatório".to_owned(),
                    }),
                }
            }
        }
        for (path, uri) in found {
            // O mesmo arquivo por outro caminho, como uma pasta e um arquivo dentro dela.
            let key = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
            if seen.insert(key) {
                files.push((path, uri));
            }
        }
    }
    files
}

/// Analisa os arquivos dos argumentos e junta os diagnósticos e os problemas.
fn check(args: &Args, cwd: &Path) -> Report {
    let mut report = Report::default();
    let problems = &mut report.problems;
    let options = super::Options(None);
    let production = args
        .tbs
        .clone()
        .or_else(|| super::dictionary_path(options, super::TBS_PRODUCTION));
    let test = args
        .tbs_test
        .clone()
        .or_else(|| super::dictionary_path(options, super::TBS_TEST));
    crate::dictionary::configure(production.clone(), test.clone());
    let dictionaries = crate::dictionary::current();
    for (path, loaded) in [
        (production, dictionaries.production.is_some()),
        (test, dictionaries.test.is_some()),
    ] {
        if let Some(path) = path.filter(|_| !loaded) {
            problems.push(Problem {
                path: Some(path.display().to_string()),
                message: "o dicionário não pôde ser lido".to_owned(),
            });
        }
    }
    let files = find_files(cwd, &args.paths, problems);
    if files.is_empty() && problems.is_empty() {
        problems.push(Problem {
            path: None,
            message: "nenhuma regra encontrada".to_owned(),
        });
    }
    // Os avisos do `senior-lsp.json`, que o servidor mostra no editor, mudam o resultado.
    let mut configs = Configs::default();
    let mut levels = HashMap::new();
    for (path, uri) in &files {
        let mut warnings = Vec::new();
        levels.insert(uri.as_str().to_owned(), configs.levels(path, &mut warnings));
        problems.extend(warnings.into_iter().map(|message| Problem {
            path: None,
            message,
        }));
    }
    let plan = CheckPlan {
        levels,
        kind: args.kind,
    };
    let work = super::workspace::plan_work(files.into_iter().map(|(p, _)| p).collect(), &plan);
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
    let mut results: Vec<FileResult> = Vec::new();
    let analyzed = super::workspace::analyze_in_threads(
        &work,
        ColumnEncoding::Utf32,
        threads,
        false,
        |_, done| {
            results.extend(done);
            Ok(())
        },
    );
    // A entrega aqui não falha, e o núcleo dá um resultado para cada arquivo, mesmo o de um
    // trabalho que deu pânico. A conferência fica para o caso de isso mudar.
    let planned: usize = work.iter().map(super::workspace::Work::files).sum();
    if let Err(e) = analyzed {
        report.problems.push(Problem {
            path: None,
            message: format!("a análise foi interrompida ({e})"),
        });
    } else if results.len() != planned {
        report.problems.push(Problem {
            path: None,
            message: format!(
                "{} de {planned} arquivos ficaram sem resultado",
                planned.abs_diff(results.len())
            ),
        });
    }
    // O arquivo do contexto que não pôde ser lido aparece uma vez, e não aparece quando é um dos
    // arquivos conferidos e a análise dele já deu o problema. O conferido que foi analisado, como
    // um JSON do modelo com a sintaxe errada, não tem problema próprio e a falha aparece.
    let checked: HashSet<PathBuf> = results
        .iter()
        .filter(|r| !matches!(r.outcome, Outcome::Analyzed(_)))
        .map(|r| r.path.clone())
        .collect();
    let mut auxiliary: Vec<(PathBuf, String, PathBuf)> = Vec::new();
    for result in &results {
        for (path, reason) in &result.auxiliary {
            if !checked.contains(path) && !auxiliary.iter().any(|(p, _, _)| p == path) {
                auxiliary.push((path.clone(), reason.clone(), result.path.clone()));
            }
        }
    }
    for result in results {
        let shown_path = shown(cwd, &result.path);
        let problem = |message: String| Problem {
            path: Some(shown_path.clone()),
            message,
        };
        match result.outcome {
            Outcome::Analyzed(analyzed) => match analyzed.diagnostics {
                Some(diagnostics) => {
                    let mut diagnostics: Vec<Diagnostic> =
                        diagnostics.into_iter().map(|d| convert(cwd, d)).collect();
                    diagnostics.sort_by_key(|d| (d.start, d.end));
                    report.files.push(FileReport {
                        shown: shown_path,
                        path: result.path,
                        diagnostics,
                    });
                }
                None => report
                    .problems
                    .push(problem("ficou fora da análise".to_owned())),
            },
            Outcome::Unreadable(reason) => report
                .problems
                .push(problem(format!("não pôde ser lido ({reason})"))),
            Outcome::Failed(message) => report
                .problems
                .push(problem(format!("ficou fora da análise ({message})"))),
            Outcome::Skipped => report
                .problems
                .push(problem("ficou fora da análise".to_owned())),
        }
    }
    for (path, reason, user) in auxiliary {
        report.problems.push(Problem {
            path: Some(shown(cwd, &path)),
            message: format!(
                "não pôde ser lido ({reason}), e a análise de {} seguiu sem ele",
                shown(cwd, &user)
            ),
        });
    }
    report.files.sort_by(|a, b| a.path.cmp(&b.path));
    report
}

fn convert(cwd: &Path, diagnostic: lsp_types::Diagnostic) -> Diagnostic {
    let code = match diagnostic.code {
        Some(NumberOrString::String(code)) => code,
        Some(NumberOrString::Number(code)) => code.to_string(),
        None => String::new(),
    };
    let related = diagnostic
        .related_information
        .unwrap_or_default()
        .into_iter()
        .map(|info| {
            let file = crate::form::path_from_uri(info.location.uri.as_str());
            Related {
                path: file
                    .as_deref()
                    .map_or_else(|| info.location.uri.as_str().to_owned(), |p| shown(cwd, p)),
                file,
                start: Position::of(info.location.range.start),
                end: Position::of(info.location.range.end),
                message: info.message,
            }
        })
        .collect();
    Diagnostic {
        start: Position::of(diagnostic.range.start),
        end: Position::of(diagnostic.range.end),
        level: Level::of(diagnostic.severity),
        code,
        message: diagnostic.message,
        related,
    }
}

/// Uma linha por diagnóstico, `caminho:linha:coluna: nível código: mensagem`, e o lugar
/// relacionado na linha seguinte, com recuo.
fn text(report: &Report, show: Level) -> String {
    let mut out = String::new();
    for file in &report.files {
        for d in file.diagnostics.iter().filter(|d| d.level >= show) {
            let (start, shown) = (d.start, &file.shown);
            out.push_str(&format!(
                "{shown}:{}:{}: {} {}: {}\n",
                start.line,
                start.column,
                d.level.name(),
                d.code,
                d.message
            ));
            for r in &d.related {
                out.push_str(&format!(
                    "  {}:{}:{}: {}\n",
                    r.path, r.start.line, r.start.column, r.message
                ));
            }
        }
    }
    out
}

/// `n` com a palavra no singular ou no plural.
fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

fn summary(report: &Report) -> String {
    let mut line = format!(
        "{}, {}, {}, {} e {}.",
        plural(
            report.files.len(),
            "arquivo analisado",
            "arquivos analisados"
        ),
        plural(report.count(Level::Error), "erro", "erros"),
        plural(report.count(Level::Warning), "aviso", "avisos"),
        plural(report.count(Level::Info), "info", "infos"),
        plural(report.count(Level::Hint), "dica", "dicas"),
    );
    if !report.problems.is_empty() {
        line.push_str(&format!(
            " A checagem não rodou por inteiro, com {}.",
            plural(report.problems.len(), "problema", "problemas")
        ));
    }
    line
}

fn position(p: Position) -> Value {
    json!({ "linha": p.line, "coluna": p.column })
}

fn json(report: &Report, show: Level) -> Value {
    let files: Vec<Value> = report
        .files
        .iter()
        .filter_map(|file| {
            let diagnostics: Vec<Value> = file
                .diagnostics
                .iter()
                .filter(|d| d.level >= show)
                .map(|d| {
                    let related: Vec<Value> = d
                        .related
                        .iter()
                        .map(|r| {
                            json!({
                                "caminho": r.path,
                                "inicio": position(r.start),
                                "fim": position(r.end),
                                "mensagem": r.message,
                            })
                        })
                        .collect();
                    json!({
                        "codigo": d.code,
                        "nivel": d.level.name(),
                        "mensagem": d.message,
                        "inicio": position(d.start),
                        "fim": position(d.end),
                        "relacionados": related,
                    })
                })
                .collect();
            (!diagnostics.is_empty())
                .then(|| json!({ "caminho": file.shown, "diagnosticos": diagnostics }))
        })
        .collect();
    let problems: Vec<Value> = report
        .problems
        .iter()
        .map(|p| json!({ "caminho": p.path, "mensagem": p.message }))
        .collect();
    json!({
        "versao": 1,
        "arquivos": files,
        "falhas": problems,
        "resumo": {
            "arquivos": report.files.len(),
            "erros": report.count(Level::Error),
            "avisos": report.count(Level::Warning),
            "infos": report.count(Level::Info),
            "dicas": report.count(Level::Hint),
        },
    })
}

/// Código, nível e descrição de cada diagnóstico, pela tabela da documentação.
fn documented() -> HashMap<&'static str, (Level, String)> {
    include_str!("../../docs/diagnosticos.md")
        .lines()
        .filter_map(|line| {
            let mut cells = line.strip_prefix("| SEN")?.split(" | ");
            let code = line.get(2..8)?;
            cells.next()?;
            let level = Level::parse(cells.next()?.trim())?;
            let case = cells.next()?.trim_end_matches(" |").replace('`', "");
            Some((code, (level, case)))
        })
        .collect()
}

/// Caminho relativo em forma de URI, com cada parte codificada e `/` entre elas.
fn relative_uri(path: &Path) -> String {
    let mut parts = Vec::new();
    for component in path.components() {
        let text = component.as_os_str().to_string_lossy();
        let mut part = String::new();
        for byte in text.bytes() {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
                part.push(byte as char);
            } else {
                part.push_str(&format!("%{byte:02X}"));
            }
        }
        parts.push(part);
    }
    parts.join("/")
}

/// O local de um arquivo no SARIF. O que está dentro da pasta atual vai relativo à raiz
/// `%SRCROOT%`, que é a pasta atual, e o que está fora vai com o URI inteiro.
fn artifact(cwd: &Path, path: &Path) -> Value {
    match path.strip_prefix(cwd) {
        Ok(relative) => json!({ "uri": relative_uri(relative), "uriBaseId": "%SRCROOT%" }),
        Err(_) => json!({ "uri": crate::form::uri_from_path(path) }),
    }
}

fn region(start: Position, end: Position) -> Value {
    json!({
        "startLine": start.line,
        "startColumn": start.column,
        "endLine": end.line,
        "endColumn": end.column,
    })
}

/// O relatório no SARIF 2.1.0, com um `run` do senior-lsp e as colunas em caracteres.
fn sarif(report: &Report, show: Level, cwd: &Path) -> Value {
    let documented = documented();
    let mut rules: BTreeMap<&str, usize> = BTreeMap::new();
    let shown: Vec<(&FileReport, &Diagnostic)> = report
        .files
        .iter()
        .flat_map(|f| f.diagnostics.iter().map(move |d| (f, d)))
        .filter(|(_, d)| d.level >= show)
        .collect();
    for (_, d) in &shown {
        rules.insert(&d.code, 0);
    }
    for (i, index) in rules.values_mut().enumerate() {
        *index = i;
    }
    let descriptors: Vec<Value> = rules
        .keys()
        .map(|&code| {
            let mut rule = json!({ "id": code, "helpUri": DOCS_URL });
            if let Some((level, case)) = documented.get(code) {
                rule["shortDescription"] = json!({ "text": case });
                rule["defaultConfiguration"] = json!({ "level": level.sarif() });
            }
            rule
        })
        .collect();
    let results: Vec<Value> = shown
        .iter()
        .map(|(file, d)| {
            let related: Vec<Value> = d
                .related
                .iter()
                .enumerate()
                .map(|(i, r)| {
                    let location = match &r.file {
                        Some(path) => artifact(cwd, path),
                        None => json!({ "uri": r.path }),
                    };
                    json!({
                        "id": i + 1,
                        "physicalLocation": {
                            "artifactLocation": location,
                            "region": region(r.start, r.end),
                        },
                        "message": { "text": r.message },
                    })
                })
                .collect();
            let mut result = json!({
                "ruleId": d.code,
                "ruleIndex": rules[d.code.as_str()],
                "level": d.level.sarif(),
                "message": { "text": d.message },
                "locations": [{
                    "physicalLocation": {
                        "artifactLocation": artifact(cwd, &file.path),
                        "region": region(d.start, d.end),
                    },
                }],
            });
            if !related.is_empty() {
                result["relatedLocations"] = Value::Array(related);
            }
            result
        })
        .collect();
    let notifications: Vec<Value> = report
        .problems
        .iter()
        .map(|p| {
            let text = match &p.path {
                Some(path) => format!("{path}: {}", p.message),
                None => p.message.clone(),
            };
            json!({ "level": "error", "message": { "text": text } })
        })
        .collect();
    let version = env!("CARGO_PKG_VERSION");
    let root = crate::form::uri_from_path(cwd);
    json!({
        "$schema": "https://json.schemastore.org/sarif-2.1.0.json",
        "version": "2.1.0",
        "runs": [{
            "tool": {
                "driver": {
                    "name": "senior-lsp",
                    "version": version,
                    "semanticVersion": version,
                    "informationUri": "https://github.com/eduardoghi/senior-lsp",
                    "rules": descriptors,
                },
            },
            "invocations": [{
                "executionSuccessful": report.problems.is_empty(),
                "toolExecutionNotifications": notifications,
            }],
            "originalUriBaseIds": {
                "%SRCROOT%": { "uri": format!("{}/", root.trim_end_matches('/')) },
            },
            "columnKind": "unicodeCodePoints",
            "results": results,
        }],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<OsString> {
        list.iter().map(OsString::from).collect()
    }

    fn run_args(list: &[&str]) -> Args {
        match parse(&args(list)) {
            Ok(Parsed::Run(args)) => args,
            other => panic!("{list:?}: {other:?}"),
        }
    }

    #[test]
    fn argumentos_com_valor_separado_ou_depois_do_igual() {
        let padrao = run_args(&[]);
        assert_eq!(padrao.paths, [PathBuf::from(".")]);
        assert_eq!(
            (padrao.kind, padrao.format, padrao.show, padrao.fail_on),
            (Context::Rule, Format::Text, Level::Warning, Level::Error)
        );
        let a = run_args(&[
            "--tbs",
            "p.tbs",
            "--tbs-teste=t.tbs",
            "--tipo",
            "tela",
            "--formato=sarif",
            "--nivel",
            "dica",
            "--falhar-em",
            "aviso",
            "a",
            "--",
            "--b",
        ]);
        assert_eq!(a.tbs, Some(PathBuf::from("p.tbs")));
        assert_eq!(a.tbs_test, Some(PathBuf::from("t.tbs")));
        assert_eq!(
            (a.kind, a.format, a.show, a.fail_on),
            (Context::Sgi, Format::Sarif, Level::Hint, Level::Warning)
        );
        assert_eq!(a.paths, [PathBuf::from("a"), PathBuf::from("--b")]);
        assert_eq!(run_args(&["--formato", "json"]).format, Format::Json);
        assert_eq!(
            run_args(&["--formato=sarif", "--formato", "texto"]).format,
            Format::Text
        );
        assert_eq!(run_args(&["--tipo", "relatorio"]).kind, Context::Report);
        assert_eq!(run_args(&["-"]).paths, [PathBuf::from("-")]);
        assert_eq!(parse(&args(&["x", "-h"])), Ok(Parsed::Help));
        assert_eq!(parse(&args(&["--help"])), Ok(Parsed::Help));
    }

    #[test]
    fn argumentos_invalidos() {
        let erro = |list: &[&str]| parse(&args(list)).unwrap_err();
        assert_eq!(erro(&["--xyz"]), "opção desconhecida: --xyz");
        assert_eq!(erro(&["--tbs"]), "falta o valor de --tbs");
        assert_eq!(
            erro(&["--formato", "xml"]),
            "valor inválido em --formato: xml"
        );
        assert_eq!(erro(&["--tipo=outro"]), "valor inválido em --tipo: outro");
        assert_eq!(erro(&["--nivel", "x"]), "valor inválido em --nivel: x");
        assert_eq!(
            erro(&["--falhar-em", "dica"]),
            "valor inválido em --falhar-em: dica"
        );
        assert_eq!(
            erro(&["--falhar-em", "info"]),
            "valor inválido em --falhar-em: info"
        );
    }

    #[test]
    fn caminho_absoluto_sem_ponto_e_relativo_na_saida() {
        let cwd = Path::new("/base/pasta");
        assert_eq!(
            absolute(cwd, Path::new("./a/../b/Rule.txt")),
            PathBuf::from("/base/pasta/b/Rule.txt")
        );
        assert_eq!(
            absolute(cwd, Path::new("../outra")),
            PathBuf::from("/base/outra")
        );
        assert_eq!(absolute(cwd, Path::new("/x/./y")), PathBuf::from("/x/y"));
        assert_eq!(
            shown(cwd, Path::new("/base/pasta/b/Rule.txt")),
            "b/Rule.txt"
        );
        assert_eq!(shown(cwd, Path::new("/base/pasta")), ".");
        assert_eq!(shown(cwd, Path::new("/base/outra")), "/base/outra");
    }

    #[test]
    fn uri_relativo_codifica_cada_parte() {
        assert_eq!(
            relative_uri(Path::new("Formulários SGI/F (1)/rule.txt")),
            "Formul%C3%A1rios%20SGI/F%20%281%29/rule.txt"
        );
        assert_eq!(relative_uri(Path::new("a-b_c.d~e/x")), "a-b_c.d~e/x");
    }

    fn diagnostic(level: Level, code: &str) -> Diagnostic {
        Diagnostic {
            start: Position { line: 1, column: 2 },
            end: Position { line: 1, column: 5 },
            level,
            code: code.to_owned(),
            message: "m".to_owned(),
            related: Vec::new(),
        }
    }

    fn report(levels: &[Level]) -> Report {
        Report {
            files: vec![FileReport {
                shown: "a/Rule.txt".to_owned(),
                path: PathBuf::from("/c/a/Rule.txt"),
                diagnostics: levels.iter().map(|&l| diagnostic(l, "SEN052")).collect(),
            }],
            problems: Vec::new(),
        }
    }

    #[test]
    fn niveis_pelo_nome_e_pela_gravidade_do_lsp() {
        let todos = [Level::Error, Level::Warning, Level::Info, Level::Hint];
        for level in todos {
            assert_eq!(Level::parse(level.name()), Some(level));
        }
        assert_eq!(Level::parse("informacao"), None);
        assert_eq!(run_args(&["--nivel", "info"]).show, Level::Info);
        let gravidades = [
            DiagnosticSeverity::ERROR,
            DiagnosticSeverity::WARNING,
            DiagnosticSeverity::INFORMATION,
            DiagnosticSeverity::HINT,
        ];
        for (severity, level) in gravidades.into_iter().zip(todos) {
            assert_eq!(Level::of(Some(severity)), level);
        }
        assert_eq!(Level::of(None), Level::Warning);
        let sarif: Vec<_> = todos.iter().map(|l| l.sarif()).collect();
        assert_eq!(sarif, ["error", "warning", "note", "note"]);
        // O info aparece com `--nivel info` e some com `--nivel aviso`, e entra no resumo.
        let r = report(&[Level::Info, Level::Hint]);
        assert_eq!(text(&r, Level::Info), "a/Rule.txt:1:2: info SEN052: m\n");
        assert_eq!(text(&r, Level::Warning), "");
        assert_eq!(json(&r, Level::Warning)["resumo"]["infos"], 1);
    }

    #[test]
    fn codigo_de_saida_pelo_falhar_em_e_nao_pelo_nivel_mostrado() {
        assert_eq!(exit_code(&report(&[]), Level::Error), 0);
        assert_eq!(exit_code(&report(&[Level::Warning]), Level::Error), 0);
        assert_eq!(exit_code(&report(&[Level::Warning]), Level::Warning), 1);
        assert_eq!(
            exit_code(&report(&[Level::Hint, Level::Info]), Level::Warning),
            0
        );
        assert_eq!(exit_code(&report(&[Level::Error]), Level::Error), 1);
        assert_eq!(exit_code(&report(&[Level::Error]), Level::Warning), 1);
        let mut com_problema = report(&[Level::Error]);
        com_problema.problems.push(Problem {
            path: None,
            message: "x".to_owned(),
        });
        assert_eq!(exit_code(&com_problema, Level::Error), 2);
        // O nível mostrado não muda a contagem nem o código.
        let r = report(&[Level::Error, Level::Hint]);
        assert_eq!(text(&r, Level::Error).lines().count(), 1);
        assert_eq!(text(&r, Level::Hint).lines().count(), 2);
        assert_eq!(json(&r, Level::Error)["resumo"]["dicas"], 1);
    }

    #[test]
    fn linha_de_texto_e_resumo() {
        let mut r = report(&[Level::Error]);
        r.files[0].diagnostics[0].related.push(Related {
            path: "b/Rule.txt".to_owned(),
            file: None,
            start: Position { line: 3, column: 4 },
            end: Position { line: 3, column: 9 },
            message: "outro lugar".to_owned(),
        });
        assert_eq!(
            text(&r, Level::Warning),
            "a/Rule.txt:1:2: erro SEN052: m\n  b/Rule.txt:3:4: outro lugar\n"
        );
        assert_eq!(
            summary(&r),
            "1 arquivo analisado, 1 erro, 0 avisos, 0 infos e 0 dicas."
        );
        r.problems.push(Problem {
            path: None,
            message: "x".to_owned(),
        });
        r.problems.push(Problem {
            path: None,
            message: "y".to_owned(),
        });
        assert!(summary(&r).ends_with("A checagem não rodou por inteiro, com 2 problemas."));
    }

    #[test]
    fn descricao_dos_codigos_pela_documentacao() {
        let docs = documented();
        let (level, case) = &docs["SEN052"];
        assert_eq!(*level, Level::Error);
        assert!(case.starts_with("chamada a uma função"), "{case}");
        assert_eq!(docs["SEN068"].0, Level::Hint);
        assert_eq!(docs["SEN086"].0, Level::Warning);
        assert!(!docs["SEN115"].1.contains('`'));
        // Toda linha da tabela entra, sem nível desconhecido.
        let rows = include_str!("../../docs/diagnosticos.md")
            .lines()
            .filter(|l| l.starts_with("| SEN"))
            .count();
        assert_eq!(docs.len(), rows);
    }

    #[test]
    fn sarif_com_lugar_relacionado_so_quando_ha() {
        let mut r = report(&[Level::Error, Level::Warning]);
        r.files[0].diagnostics[0].related.push(Related {
            path: "a/Outra.txt".to_owned(),
            file: Some(PathBuf::from("/c/a/Outra.txt")),
            start: Position { line: 3, column: 4 },
            end: Position { line: 3, column: 9 },
            message: "outro lugar".to_owned(),
        });
        let sarif = sarif(&r, Level::Hint, Path::new("/c"));
        let results = &sarif["runs"][0]["results"];
        let related = &results[0]["relatedLocations"][0];
        assert_eq!(related["id"], 1);
        assert_eq!(related["message"]["text"], "outro lugar");
        let location = &related["physicalLocation"];
        assert_eq!(location["artifactLocation"]["uri"], "a/Outra.txt");
        assert_eq!(location["artifactLocation"]["uriBaseId"], "%SRCROOT%");
        assert_eq!(location["region"]["startColumn"], 4);
        assert!(results[1].get("relatedLocations").is_none());
    }
}
