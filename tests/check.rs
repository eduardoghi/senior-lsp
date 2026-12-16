//! O `senior-lsp check` pelo binário, nas regras fictícias de `tests/fixtures/check`, com o
//! dicionário fictício.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::Value;

mod support;

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/check")
}

fn tbs() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/dicionario-ficticio.tbs")
}

/// Roda o binário na pasta, sem os dicionários do ambiente.
fn run_in(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_senior-lsp"))
        .env_remove("SENIOR_LSP_TBS_PRODUCAO")
        .env_remove("SENIOR_LSP_TBS_TESTE")
        .current_dir(dir)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

/// `check` nas regras fictícias com o dicionário fictício.
fn check(args: &[&str]) -> Output {
    let tbs = tbs();
    let mut all = vec!["check", "--tbs", tbs.to_str().unwrap()];
    all.extend(args);
    run_in(&fixtures(), &all)
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone())
        .unwrap()
        .replace('\\', "/")
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).replace('\\', "/")
}

/// A saída em JSON, com o separador de pastas do Windows trocado por `/`, como no [`stdout`].
fn json(output: &Output) -> Value {
    let text = String::from_utf8(output.stdout.clone()).unwrap();
    serde_json::from_str(&text.replace("\\\\", "/")).unwrap()
}

/// A saída em JSON como veio.
fn json_bruto(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap()
}

const PASTA: &str = "\
Formulários SGI/interface/F1/actions/A1/rule.txt:2:10: erro SEN047: Valor alfa para o parâmetro p, que é numérico (são incompatíveis).
Formulários SGI/interface/F1/rule.txt:2:24: dica SEN091: O parâmetro p não é usado no corpo da função.
Modelos/M1.GER/Cabecalho.json:5:32: erro SEN047: Valor alfa para o parâmetro N, que é numérico (são incompatíveis).
Modelos/M1.GER/regras/Cabecalho.Campo01.SOnPrint.txt:4:1: aviso SEN052: Não há função com esse nome no ERP nem definir funcao no arquivo. O compilador lê o nome como variável (falta \"=\").
Regras/Acentos/Rule.txt:2:26: erro SEN052: Não há função com esse nome no ERP nem definir funcao no arquivo. O compilador lê o nome como variável (falta \"=\").
Regras/Acentos/Rule.txt:6:1: erro SEN071: Código depois de Cancel não é executado.
Regras/Nativa/Rule.txt:2:17: aviso SEN115: O campo CodEmp está em mais de uma tabela do FROM (E070EMP e E070FIL). O comando compila no SQL nativo, mas o banco recusa a coluna ambígua na execução. Escreva a tabela na frente, como E070EMP.CodEmp.
Regras/Nativa/Rule.txt:2:25: dica SEN076: A regra não lê o campo E070FIL.NomFil que o SELECT do cursor CUR busca.
Regras/SS2/Rule.txt:2:17: erro SEN082: O campo CodEmp está em mais de uma tabela do FROM (E070EMP e E070FIL), e o Senior SQL 2 não compila a coluna sem a tabela. Escreva a tabela na frente, como E070EMP.CodEmp.
Regras/SS2/Rule.txt:2:25: dica SEN076: A regra não lê o campo E070FIL.NomFil que o SELECT do cursor CUR busca.
Regras/SS2/Rule.txt:5:16: dica SEN068: nSobra é definido e nunca usado neste arquivo.
";

#[test]
fn pasta_inteira_com_contextos_configuracao_e_diretivas() {
    let output = check(&["--nivel", "dica"]);
    // O SS2 tem a opção do Senior SQL 2, e a mesma coluna ambígua é erro lá e aviso no nativo. A
    // ação do formulário vê a função da regra do formulário, e o campo do modelo vê a função da
    // regra separada. O `senior-lsp.json` sobe o SEN071 para erro e desliga o SEN068 na pasta
    // Nativa, e baixa o SEN052 para aviso em Modelos. A diretiva esconde o SEN052 da linha 4 da
    // regra Acentos.
    assert_eq!(stdout(&output), PASTA);
    assert_eq!(output.status.code(), Some(1));
    assert!(
        stderr(&output).ends_with("9 arquivos analisados, 5 erros, 2 avisos, 0 infos e 4 dicas.\n"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn sem_caminho_e_a_pasta_atual() {
    assert_eq!(stdout(&check(&["--nivel", "dica", "."])), PASTA);
}

#[test]
fn coluna_em_caracteres() {
    let output = check(&["--formato", "json", "Regras/Acentos", "Modelos"]);
    let json = json(&output);
    let position = |file: usize, diagnostic: usize| {
        let d = &json["arquivos"][file]["diagnosticos"][diagnostic];
        (d["inicio"]["linha"].clone(), d["inicio"]["coluna"].clone())
    };
    // `aTexto = "ação é única"; Inexistente(aTexto);` em cp1252. Em bytes de UTF-8 seriam 29.
    assert_eq!(json["arquivos"][2]["caminho"], "Regras/Acentos/Rule.txt");
    assert_eq!(position(2, 0), (2.into(), 26.into()));
    // `    "aNome = \"😀 ação\"; Dobro(aNome);"` em UTF-8. Seriam 33 em UTF-16 e 38 em bytes.
    assert_eq!(
        json["arquivos"][0]["caminho"],
        "Modelos/M1.GER/Cabecalho.json"
    );
    assert_eq!(position(0, 0), (5.into(), 32.into()));
    let fim = &json["arquivos"][0]["diagnosticos"][0]["fim"];
    assert_eq!(
        (fim["linha"].clone(), fim["coluna"].clone()),
        (5.into(), 37.into())
    );
}

#[test]
fn nivel_muda_so_a_exibicao() {
    // Na pasta Nativa há um aviso e uma dica.
    let resumo = |output: &Output| json(output)["resumo"].clone();
    let todos = check(&["--formato", "json", "--nivel", "dica", "Regras/Nativa"]);
    let erros = check(&["--formato", "json", "--nivel", "erro", "Regras/Nativa"]);
    assert_eq!(
        json(&todos)["arquivos"][0]["diagnosticos"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(json(&erros)["arquivos"], serde_json::json!([]));
    assert_eq!(resumo(&todos), resumo(&erros));
    assert_eq!(resumo(&erros)["avisos"], 1);
    assert_eq!(resumo(&erros)["dicas"], 1);
    assert_eq!(todos.status.code(), Some(0));
    assert_eq!(erros.status.code(), Some(0));
    // O padrão mostra do aviso para cima.
    let texto = stdout(&check(&["Regras/Nativa"]));
    assert!(
        texto.contains(" aviso SEN115: ") && !texto.contains(" dica "),
        "{texto}"
    );
    // O `--falhar-em aviso` sai com 1 mesmo quando o `--nivel` esconde o aviso.
    let falha = check(&["--nivel", "erro", "--falhar-em", "aviso", "Regras/Nativa"]);
    assert_eq!(stdout(&falha), "");
    assert_eq!(falha.status.code(), Some(1));
}

#[test]
fn arquivo_avulso_com_o_contexto_do_formulario_e_do_modelo() {
    let pasta = check(&["--formato", "json", "--nivel", "dica"]);
    let um = |caminho: &str, codigo: i32| {
        let output = check(&["--formato", "json", "--nivel", "dica", caminho]);
        assert_eq!(output.status.code(), Some(codigo), "{}", stderr(&output));
        let arquivos = json(&output)["arquivos"].clone();
        let na_pasta = json(&pasta)["arquivos"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["caminho"] == caminho)
            .cloned()
            .unwrap();
        assert_eq!(arquivos, serde_json::json!([na_pasta]), "{caminho}");
    };
    // A função da regra do formulário e a da regra separada do modelo continuam conhecidas, e só
    // sai o tipo errado do parâmetro ou a função que não existe em lugar nenhum.
    um("Formulários SGI/interface/F1/actions/A1/rule.txt", 1);
    // Só um aviso, pelo `senior-lsp.json` da pasta de cima.
    um("Modelos/M1.GER/regras/Cabecalho.Campo01.SOnPrint.txt", 0);
    um("Modelos/M1.GER/Cabecalho.json", 1);
    um("Regras/SS2/Rule.txt", 1);
}

#[test]
fn texto_avulso_vale_como_regra_do_tipo() {
    let comum = check(&["--nivel", "dica", "avulsa.txt"]);
    assert_eq!(
        stdout(&comum),
        "avulsa.txt:3:1: erro SEN052: Não há função com esse nome no ERP nem definir funcao no \
         arquivo. O compilador lê o nome como variável (falta \"=\").\n"
    );
    // A tela não tem o SEN068, e a variável usada não muda nada. O `Desconhecida` continua.
    let tela = check(&["--tipo", "tela", "avulsa.txt"]);
    assert_eq!(stdout(&tela), stdout(&comum));
    // Na pasta ele fica de fora, como na análise da pasta do servidor.
    assert!(!stdout(&check(&["--nivel", "dica", "."])).contains("avulsa.txt"));
}

#[test]
fn caminhos_sobrepostos_analisam_cada_arquivo_uma_vez() {
    let output = check(&[
        "--formato",
        "json",
        "--nivel",
        "dica",
        "Regras",
        "Regras/SS2/Rule.txt",
        "./Regras/../Regras/SS2",
        "Regras/SS2/../SS2/Rule.txt",
    ]);
    let json = json(&output);
    assert_eq!(json["resumo"]["arquivos"], 3);
    let caminhos: Vec<_> = json["arquivos"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["caminho"].as_str().unwrap().replace('\\', "/"))
        .collect();
    assert_eq!(
        caminhos,
        [
            "Regras/Acentos/Rule.txt",
            "Regras/Nativa/Rule.txt",
            "Regras/SS2/Rule.txt"
        ]
    );
}

/// Pasta temporária própria do teste, apagada no fim.
struct Temp(PathBuf);

impl Temp {
    fn new(name: &str) -> Temp {
        let dir =
            std::env::temp_dir().join(format!("senior-lsp-check-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("Regras/R1")).unwrap();
        std::fs::write(
            dir.join("Regras/R1/Rule.txt"),
            "Definir Numero n;\nn = 1;\n",
        )
        .unwrap();
        Temp(dir)
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        #[cfg(unix)]
        for entry in walk(&self.0) {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&entry, std::fs::Permissions::from_mode(0o755));
        }
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(unix)]
fn walk(dir: &Path) -> Vec<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o755));
    let mut all = vec![dir.to_path_buf()];
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            all.extend(walk(&entry.path()));
        }
    }
    all
}

#[test]
fn sem_problema_sai_com_zero() {
    let temp = Temp::new("zero");
    let output = run_in(&temp.0, &["check"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(stdout(&output), "");
    assert_eq!(
        stderr(&output),
        "1 arquivo analisado, 0 erros, 0 avisos, 0 infos e 0 dicas.\n"
    );
}

/// O `check` que não roda inteiro sai com 2, mesmo com erro nas regras, e diz o motivo.
fn incompleto(dir: &Path, args: &[&str], motivo: &str) {
    let mut all = vec!["check", "--formato", "json"];
    all.extend(args);
    let output = run_in(dir, &all);
    assert_eq!(
        output.status.code(),
        Some(2),
        "{args:?}: {}",
        stderr(&output)
    );
    assert!(
        stderr(&output).contains(motivo),
        "{args:?}: {}",
        stderr(&output)
    );
    let falhas: Vec<String> = json(&output)["falhas"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| match f["caminho"].as_str() {
            Some(caminho) => format!("{caminho}: {}", f["mensagem"].as_str().unwrap()),
            None => f["mensagem"].as_str().unwrap().to_owned(),
        })
        .map(|f| f.replace('\\', "/"))
        .collect();
    assert!(
        falhas.iter().any(|f| f.contains(motivo)),
        "{args:?}: {falhas:?}"
    );
}

#[test]
fn caminho_que_nao_existe_ou_nao_e_regra() {
    let dir = fixtures();
    incompleto(&dir, &["nada", "Regras"], "nada: não pôde ser lido");
    incompleto(
        &dir,
        &["senior-lsp.json"],
        "senior-lsp.json: não é regra nem JSON de modelo de relatório",
    );
    incompleto(&dir, &["Regras/SS2/General_Infos.json"], "não é regra");
    let temp = Temp::new("vazia");
    std::fs::remove_dir_all(temp.0.join("Regras")).unwrap();
    incompleto(&temp.0, &[], "nenhuma regra encontrada");
}

#[test]
fn dicionario_que_nao_carrega() {
    let temp = Temp::new("tbs");
    incompleto(
        &temp.0,
        &["--tbs", "falta.tbs"],
        "falta.tbs: o dicionário não pôde ser lido",
    );
    std::fs::write(temp.0.join("ruim.tbs"), "não é dicionário").unwrap();
    incompleto(
        &temp.0,
        &["--tbs-teste", "ruim.tbs"],
        "ruim.tbs: o dicionário não pôde ser lido",
    );
    // A variável de ambiente vale sem a opção.
    let output = Command::new(env!("CARGO_BIN_EXE_senior-lsp"))
        .env("SENIOR_LSP_TBS_PRODUCAO", "falta.tbs")
        .env_remove("SENIOR_LSP_TBS_TESTE")
        .current_dir(&temp.0)
        .arg("check")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(stderr(&output).contains("falta.tbs: o dicionário não pôde ser lido"));
}

#[test]
fn configuracao_com_problema() {
    let temp = Temp::new("config");
    std::fs::write(temp.0.join("senior-lsp.json"), "{ quebrado").unwrap();
    incompleto(&temp.0, &[], "senior-lsp.json");
    std::fs::write(
        temp.0.join("senior-lsp.json"),
        r#"{ "diagnostics": { "SEN999": "off" } }"#,
    )
    .unwrap();
    incompleto(&temp.0, &[], "SEN999");
}

#[test]
fn regra_com_byte_que_o_cp1252_nao_usa() {
    let temp = Temp::new("cp1252");
    std::fs::write(temp.0.join("Regras/R1/Rule.txt"), b"x = 1;\x81\n").unwrap();
    incompleto(&temp.0, &[], "o texto tem bytes que o cp1252 não usa");
    // O mesmo arquivo citado direto.
    incompleto(&temp.0, &["Regras/R1/Rule.txt"], "não pôde ser lido");
}

/// Sem permissão de leitura, a não ser que o teste rode como root, que lê tudo.
#[cfg(unix)]
fn sem_leitura(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o000)).unwrap();
    std::fs::read_dir(path).is_err() && std::fs::read(path).is_err()
}

#[cfg(unix)]
#[test]
fn pasta_e_arquivo_sem_permissao() {
    let temp = Temp::new("permissao");
    std::fs::create_dir_all(temp.0.join("Regras/R2")).unwrap();
    std::fs::write(temp.0.join("Regras/R2/Rule.txt"), "x = 1;\n").unwrap();
    if !sem_leitura(&temp.0.join("Regras/R2")) {
        return;
    }
    incompleto(&temp.0, &[], "Regras/R2: não pôde ser lido");
    walk(&temp.0);
    if !sem_leitura(&temp.0.join("Regras/R2/Rule.txt")) {
        return;
    }
    incompleto(&temp.0, &[], "Regras/R2/Rule.txt: não pôde ser lido");
}

#[test]
fn argumentos_do_binario() {
    let dir = fixtures();
    let versao = run_in(&dir, &["--version"]);
    assert_eq!(
        stdout(&versao),
        format!("senior-lsp {}\n", env!("CARGO_PKG_VERSION"))
    );
    assert!(stdout(&run_in(&dir, &["--help"])).contains("senior-lsp check"));
    let ajuda = run_in(&dir, &["check", "--help"]);
    assert_eq!(ajuda.status.code(), Some(0));
    assert!(stdout(&ajuda).contains("--falhar-em"));
    for args in [
        &["desconhecido"][..],
        &["--stdio", "x"],
        &["--version", "x"],
        &["--help", "x"],
    ] {
        let output = run_in(&dir, args);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(
            stderr(&output).contains("argumento desconhecido"),
            "{args:?}"
        );
    }
    // O subcomando `tbs` continua como antes.
    let tbs = tbs();
    let tabelas = run_in(&dir, &["tbs", tbs.to_str().unwrap()]);
    assert_eq!(tabelas.status.code(), Some(0));
    assert!(
        stdout(&tabelas).starts_with("E070EMP\t"),
        "{}",
        stdout(&tabelas)
    );
    let output = run_in(&dir, &["check", "--formato", "xml"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(stderr(&output).contains("valor inválido em --formato: xml"));
    assert_eq!(stdout(&output), "");
    // O `--stdio` que os editores mandam continua iniciando o servidor.
    let servidor = Command::new(env!("CARGO_BIN_EXE_senior-lsp"))
        .arg("--stdio")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let log = stderr(&servidor);
    assert!(log.contains(" iniciado"), "{log}");
}

/// O SARIF conforme o esquema oficial do OASIS e com o que o GitHub Code Scanning usa.
#[test]
fn sarif_valido_para_o_github() {
    let output = check(&["--formato", "sarif", "--nivel", "dica"]);
    assert_eq!(output.status.code(), Some(1));
    let sarif = json_bruto(&output);
    let schema: Value =
        serde_json::from_str(include_str!("fixtures/sarif/sarif-schema-2.1.0.json")).unwrap();
    let validator = jsonschema::options()
        .should_validate_formats(true)
        .build(&schema)
        .unwrap();
    let errors: Vec<String> = validator
        .iter_errors(&sarif)
        .map(|e| e.to_string())
        .collect();
    assert!(errors.is_empty(), "{errors:#?}");

    assert_eq!(sarif["version"], "2.1.0");
    let run = &sarif["runs"][0];
    assert_eq!(run["tool"]["driver"]["name"], "senior-lsp");
    assert_eq!(run["columnKind"], "unicodeCodePoints");
    assert_eq!(run["invocations"][0]["executionSuccessful"], true);
    let root = run["originalUriBaseIds"]["%SRCROOT%"]["uri"]
        .as_str()
        .unwrap();
    assert!(
        root.starts_with("file:///") && root.ends_with('/'),
        "{root}"
    );
    let rules = run["tool"]["driver"]["rules"].as_array().unwrap();
    let results = run["results"].as_array().unwrap();
    assert_eq!(results.len(), PASTA.lines().count());
    for result in results {
        let rule = &rules[result["ruleIndex"].as_u64().unwrap() as usize];
        assert_eq!(rule["id"], result["ruleId"]);
        assert!(rule["shortDescription"]["text"].as_str().unwrap().len() > 10);
        assert!(["error", "warning", "note"].contains(&result["level"].as_str().unwrap()));
        let location = &result["locations"][0]["physicalLocation"];
        assert_eq!(location["artifactLocation"]["uriBaseId"], "%SRCROOT%");
        let uri = location["artifactLocation"]["uri"].as_str().unwrap();
        assert!(!uri.contains(['\\', ' ']) && !uri.starts_with('/'), "{uri}");
        assert!(location["region"]["startLine"].as_u64().unwrap() >= 1);
    }
    // Os códigos aparecem uma vez cada, em ordem.
    let ids: Vec<_> = rules.iter().map(|r| r["id"].as_str().unwrap()).collect();
    let mut sorted = ids.clone();
    sorted.sort();
    sorted.dedup();
    assert_eq!(ids, sorted);
    // A coluna é a mesma do texto, em caracteres, e o caminho vai codificado.
    let modelo = results
        .iter()
        .find(|r| {
            r["locations"][0]["physicalLocation"]["artifactLocation"]["uri"]
                == "Modelos/M1.GER/Cabecalho.json"
        })
        .unwrap();
    let region = &modelo["locations"][0]["physicalLocation"]["region"];
    assert_eq!(
        (region["startLine"].clone(), region["startColumn"].clone()),
        (5.into(), 32.into())
    );
    assert!(results.iter().any(|r| {
        r["locations"][0]["physicalLocation"]["artifactLocation"]["uri"]
            == "Formul%C3%A1rios%20SGI/interface/F1/actions/A1/rule.txt"
    }));
}

#[test]
fn sarif_com_falha_e_sem_resultado() {
    let output = check(&["--formato", "sarif", "nada"]);
    assert_eq!(output.status.code(), Some(2));
    let sarif = json_bruto(&output);
    let run = &sarif["runs"][0];
    assert_eq!(run["invocations"][0]["executionSuccessful"], false);
    let notification = &run["invocations"][0]["toolExecutionNotifications"][0];
    assert_eq!(notification["level"], "error");
    assert!(
        notification["message"]["text"]
            .as_str()
            .unwrap()
            .starts_with("nada: ")
    );
    assert_eq!(run["results"], serde_json::json!([]));
    assert_eq!(run["tool"]["driver"]["rules"], serde_json::json!([]));
}

/// O `check` dá exatamente os diagnósticos que o servidor publica na análise da pasta, de todos
/// os níveis e nas mesmas posições, com e sem dicionário.
#[test]
fn mesmos_diagnosticos_do_servidor() {
    let dir = fixtures();
    for tbs in [None, Some(tbs())] {
        let (_, pelo_lsp) = support::diagnosticos_pelo_lsp(&dir, tbs.as_deref());
        let (codigo, pelo_check) = support::diagnosticos_pelo_check(&dir, tbs.as_deref());
        assert!(!pelo_lsp.is_empty());
        assert_eq!(pelo_check, pelo_lsp, "dicionário {tbs:?}");
        assert_eq!(codigo, 1);
    }
}

/// A saída que não pôde ser escrita, como num disco cheio, não pode passar por sucesso.
#[cfg(target_os = "linux")]
#[test]
fn erro_ao_escrever_a_saida() {
    // As regras fictícias têm erro, então o texto também tem o que escrever.
    for args in [&["check"][..], &["check", "--formato", "json"]] {
        let full = std::fs::OpenOptions::new()
            .write(true)
            .open("/dev/full")
            .unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_senior-lsp"))
            .env_remove("SENIOR_LSP_TBS_PRODUCAO")
            .env_remove("SENIOR_LSP_TBS_TESTE")
            .current_dir(fixtures())
            .args(args)
            .stdout(full)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(
            stderr(&output).contains("a saída não pôde ser escrita"),
            "{args:?}: {}",
            stderr(&output)
        );
    }
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

/// Cópia das regras fictícias numa pasta temporária, para estragar um arquivo.
fn copia(name: &str) -> Temp {
    let temp = Temp::new(name);
    copy_dir(&fixtures(), &temp.0);
    temp
}

/// Byte que o cp1252 não usa e que não é UTF-8, no fim do arquivo.
fn estraga(path: &Path) {
    let mut bytes = std::fs::read(path).unwrap();
    bytes.extend_from_slice(b"\x81\r\n");
    std::fs::write(path, bytes).unwrap();
}

/// O arquivo que monta o contexto de outro e não pôde ser lido deixa a checagem incompleta, mesmo
/// quando o arquivo conferido foi lido.
#[test]
fn arquivo_auxiliar_do_contexto_que_nao_pode_ser_lido() {
    let casos = [
        // A regra do formulário, de onde vem a função que a ação usa.
        (
            "Formulários SGI/interface/F1/rule.txt",
            "Formulários SGI/interface/F1/actions/A1/rule.txt",
        ),
        // As funções do modelo, numa regra separada.
        (
            "Modelos/M1.GER/regras/Base_Structure.SFunctionRule.txt",
            "Modelos/M1.GER/regras/Cabecalho.Campo01.SOnPrint.txt",
        ),
        // Outro JSON do modelo.
        (
            "Modelos/M1.GER/Base_Structure.json",
            "Modelos/M1.GER/Cabecalho.json",
        ),
    ];
    for (auxiliar, conferido) in casos {
        let temp = copia("auxiliar");
        estraga(&temp.0.join(auxiliar));
        incompleto(
            &temp.0,
            &[conferido],
            &format!("{auxiliar}: não pôde ser lido"),
        );
    }
    // A opção do Senior SQL 2 que não dá para ler deixa o modo da regra desconhecido.
    let temp = copia("opcoes");
    std::fs::write(temp.0.join("Regras/SS2/General_Infos.json"), "{ quebrado").unwrap();
    incompleto(
        &temp.0,
        &["Regras/SS2/Rule.txt"],
        "Regras/SS2/General_Infos.json: não pôde ser lido",
    );
}

#[cfg(unix)]
#[test]
fn arquivo_auxiliar_sem_permissao() {
    let temp = copia("auxiliar-permissao");
    let options = temp.0.join("Regras/SS2/General_Infos.json");
    if !sem_leitura(&options) {
        return;
    }
    incompleto(
        &temp.0,
        &["Regras/SS2/Rule.txt"],
        "Regras/SS2/General_Infos.json: não pôde ser lido",
    );
}

/// JSON do contexto com a codificação certa e a sintaxe errada, conferido sozinho e na pasta
/// inteira. O editor segue com o que conseguir tirar dele, e a checagem fica incompleta.
#[test]
fn json_do_contexto_com_sintaxe_invalida() {
    let casos = [
        // Outro JSON do modelo, que na pasta também é um dos arquivos conferidos.
        (
            "Modelos/M1.GER/Base_Structure.json",
            "Modelos/M1.GER/Cabecalho.json",
        ),
        // A definição da tabela do formulário, que dá a ordem das ações.
        (
            "Formulários SGI/interface/F1/tables/T1/definition.json",
            "Formulários SGI/interface/F1/actions/A1/rule.txt",
        ),
        // A definição dos campos do formulário.
        (
            "Formulários SGI/interface/F1/fields/definition.json",
            "Formulários SGI/interface/F1/actions/A1/rule.txt",
        ),
    ];
    for (auxiliar, conferido) in casos {
        for caminhos in [&[conferido][..], &[]] {
            let temp = copia("sintaxe");
            let path = temp.0.join(auxiliar);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, "{ \"name\": \"ação\", ").unwrap();
            incompleto(
                &temp.0,
                caminhos,
                &format!("{auxiliar}: não pôde ser lido (JSON inválido"),
            );
        }
    }
}

/// Cada arquivo do contexto com problema aparece uma vez, mesmo usado por vários arquivos
/// conferidos.
#[test]
fn arquivo_do_contexto_aparece_uma_vez() {
    let temp = copia("uma-vez");
    let modelo = temp.0.join("Modelos/M1.GER");
    std::fs::write(modelo.join("Base_Structure.json"), "{ \"a\": ").unwrap();
    std::fs::write(modelo.join("Rodape.json"), "{ \"b\": ").unwrap();
    let output = run_in(&temp.0, &["check", "--formato", "json"]);
    assert_eq!(output.status.code(), Some(2));
    let falhas: Vec<String> = json(&output)["falhas"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["caminho"].as_str().unwrap().replace('\\', "/"))
        .collect();
    assert_eq!(
        falhas,
        [
            "Modelos/M1.GER/Base_Structure.json",
            "Modelos/M1.GER/Rodape.json"
        ]
    );
}

/// O exemplo do GitHub Actions baixa o binário de um release fixo. A versão anda junto com a do
/// Cargo.toml para o exemplo não ficar num release sem o que a documentação descreve.
#[test]
fn exemplo_do_github_actions_na_versao_do_cargo() {
    let doc = include_str!("../docs/linha-de-comando.md");
    let version = env!("CARGO_PKG_VERSION");
    assert!(
        // lines() tira também o \r do checkout com CRLF no Windows.
        doc.lines()
            .any(|l| l.ends_with(&format!("/releases/download/v{version}"))),
        "o exemplo do GitHub Actions não está na versão {version}"
    );
    assert!(!doc.contains("/releases/latest/"));
    assert!(doc.contains("sha256sum -c"));
}
