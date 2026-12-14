//! Funções que o ERP já traz, como `IntParaAlfa`, com as declarações que o compilador usa para
//! conferir as chamadas.
//!
//! Todo compilador recebe o grupo de regra, e a tela SGI e o relatório acrescentam as funções
//! deles. Um nome fora desses grupos e sem `definir funcao` no arquivo não compila. Os arquivos têm uma
//! declaração por linha, na ordem em que o compilador registra, e vale a primeira de cada nome.

use rustc_hash::FxHashMap;
use std::borrow::Cow;
use std::sync::LazyLock;

use crate::symbols::VarType;

/// Onde a regra roda, pela pasta da exportação do gerenciador de artefatos. O compilador da regra
/// de web service não acrescenta funções, então ela conta como regra comum.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Context {
    /// Regra comum, como a de identificador e a de web service, e tudo fora de `Formulários SGI`.
    Rule,
    /// Regra de tela SGI, na pasta `Formulários SGI`.
    Sgi,
    /// Regra de modelo de relatório, nos JSON da pasta `Modelos` ou separada em `regras/*.txt`.
    Report,
}

impl Context {
    /// Contexto pelo caminho do arquivo, em forma de URI (`file:///...`).
    pub fn from_uri(uri: &str) -> Context {
        let path = percent_decode(uri);
        let mut segments = path.split('/');
        if segments
            .clone()
            .any(|s| s.eq_ignore_ascii_case("Formulários SGI"))
        {
            Context::Sgi
        } else if segments.any(|s| s.eq_ignore_ascii_case("Modelos"))
            && (path.to_ascii_lowercase().ends_with(".json")
                || crate::report::is_rule_file(std::path::Path::new(&path)))
        {
            Context::Report
        } else {
            Context::Rule
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Param {
    pub ty: VarType,
    pub by_ref: bool,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Builtin {
    pub name: &'static str,
    /// A declaração como o compilador registra, sem comentários.
    pub decl: &'static str,
    pub params: Vec<Param>,
}

struct Table {
    builtins: Vec<Builtin>,
    /// Contexto de cada função de `builtins`, na mesma posição, ou `None` quando existe em todos.
    contexts: Vec<Option<Context>>,
    /// Nome em maiúsculas para o índice em `builtins` e o contexto em que ela existe, ou `None`
    /// quando existe em todos.
    index: FxHashMap<String, (usize, Option<Context>)>,
}

static TABLE: LazyLock<Table> = LazyLock::new(|| {
    let mut table = Table {
        builtins: Vec::new(),
        contexts: Vec::new(),
        index: FxHashMap::default(),
    };
    for (source, only) in [
        (include_str!("builtins/regra.txt"), None),
        (include_str!("builtins/sgi.txt"), Some(Context::Sgi)),
        (
            include_str!("builtins/relatorio.txt"),
            Some(Context::Report),
        ),
    ] {
        for line in source.lines().filter(|l| !l.trim().is_empty()) {
            let builtin = parse_decl(line).expect("declaração embutida fora do formato");
            let key = builtin.name.to_uppercase();
            if !table.index.contains_key(&key) {
                table.index.insert(key, (table.builtins.len(), only));
                table.builtins.push(builtin);
                table.contexts.push(only);
            }
        }
    }
    table
});

/// Variáveis do sistema, como `DatSis` e `NomUsu`, pelo nome em maiúsculas. O ERP registra todas
/// juntas quando cria o ambiente das regras, sem depender de onde a regra roda. O arquivo traz uma
/// por linha como `definir`, com o tipo que o compilador recebe.
static SYSTEM_VARIABLES: LazyLock<FxHashMap<String, VarType>> = LazyLock::new(|| {
    include_str!("builtins/variaveis.txt")
        .lines()
        .filter_map(|line| {
            let mut words = line.trim_end_matches(';').split_whitespace().skip(1);
            let ty = match words.next()? {
                "Alfa" => VarType::Alfa,
                "Numero" => VarType::Numero,
                "Data" => VarType::Data,
                _ => return None,
            };
            Some((words.next()?.to_uppercase(), ty))
        })
        .collect()
});

/// Endereço da documentação online da Senior, que antecede o caminho de cada página.
const DOCUMENTATION: &str = "https://documentacao.senior.com.br/";

/// Página de cada função na documentação da Senior, pelo nome em maiúsculas. O arquivo vem do
/// `scripts/documentacao.py`, que lê o sitemap do manual da linguagem e o índice das funções do ERP.
static DOCUMENTATION_PAGES: LazyLock<FxHashMap<String, &'static str>> = LazyLock::new(|| {
    include_str!("builtins/documentacao.txt")
        .lines()
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| {
            let (name, path) = line.split_once(' ')?;
            Some((name.to_uppercase(), path.trim()))
        })
        .collect()
});

/// Endereço da página da função na documentação da Senior, quando ela tem uma.
pub fn documentation(name: &str) -> Option<String> {
    let path = crate::with_upper(name, |upper| DOCUMENTATION_PAGES.get(upper))?;
    Some(format!("{DOCUMENTATION}{path}"))
}

/// Campos que o SGI acrescenta a toda tela, todos alfa. Eles não aparecem na exportação.
const SGI_FIELDS: [&str; 4] = ["CODOPE", "MSGERRO", "MSGAVISO", "TELOPE"];

/// Tipo da variável do sistema com esse nome, incluindo os campos que a tela SGI sempre tem.
pub fn system_variable(name: &str, context: Context) -> Option<VarType> {
    crate::with_upper(name, |upper| {
        if context == Context::Sgi && SGI_FIELDS.contains(&upper) {
            return Some(VarType::Alfa);
        }
        SYSTEM_VARIABLES.get(upper).copied()
    })
}

/// Todas as funções do ERP do contexto, na ordem dos arquivos de declaração. Percorrer o índice
/// daria uma ordem que muda com o espalhamento, e o completar ficaria diferente a cada execução.
pub fn all(context: Context) -> impl Iterator<Item = &'static Builtin> {
    TABLE
        .builtins
        .iter()
        .zip(&TABLE.contexts)
        .filter(move |&(_, only)| only.is_none_or(|c| c == context))
        .map(|(builtin, _)| builtin)
}

/// Função do ERP com esse nome no contexto, sem diferença de caixa.
pub fn lookup(name: &str, context: Context) -> Option<&'static Builtin> {
    let &(i, only) = crate::with_upper(name, |upper| TABLE.index.get(upper))?;
    only.is_none_or(|c| c == context)
        .then(|| &TABLE.builtins[i])
}

/// Nomes antigos que o ERP troca pelos atuais antes de compilar uma regra de versão anterior,
/// como `ConverteParaMaiusculo2` por `ConverteParaMaiusculo`. Como a troca pode mexer nos
/// parâmetros, a chamada a um deles não é conferida, só deixa de ser nome desconhecido.
pub fn converted(name: &str) -> Option<&'static str> {
    const NAMES: [(&str, &str); 3] = [
        ("ConverteParaMaiusculo2", "ConverteParaMaiusculo"),
        ("ConverteParaMinusculo2", "ConverteParaMinusculo"),
        ("EnviarEMail2", "EnviarEMail"),
    ];
    NAMES
        .iter()
        .find(|(old, _)| old.eq_ignore_ascii_case(name))
        .map(|&(_, new)| new)
}

/// Variável que o ERP define antes de rodar a regra de um identificador.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdentifierVariable {
    /// Nome como o ERP escreve.
    pub name: Cow<'static, str>,
    /// `None` quando o ERP passa alfa em alguns pontos de execução e número em outros.
    pub ty: Option<VarType>,
    /// O ERP lê o valor de volta depois da regra, então a regra pode mudá-lo.
    pub returns: bool,
    pub description: Cow<'static, str>,
}

/// Identificador de regra do ERP, o ponto em que o ERP roda a regra ligada a ele.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identifier {
    /// Código com o módulo na frente, como `CPR-440VLRMO01`.
    pub code: &'static str,
    /// Página da documentação, quando ela não segue o código.
    page: Option<&'static str>,
    pub purpose: &'static str,
    pub variables: Vec<IdentifierVariable>,
    /// Tabelas que o ERP expõe à regra, lidas como `TABELA.Campo`.
    pub tables: Vec<IdentifierTable>,
    /// Tabelas de que o ERP cria uma variável por campo.
    pub variable_tables: Vec<IdentifierVariableTable>,
}

/// Tabela de que o ERP cria uma variável por campo, com o nome do campo entre o prefixo e o
/// sufixo e o tipo do campo. Os campos saem do dicionário de dados. A tabela `*` é uma que só se
/// sabe na execução, como a da integração cadastrada, e aí vale qualquer nome com o prefixo e o
/// sufixo. A tabela `#` é uma variável por número, quando a quantidade vem dos dados ou da regra, e
/// aí vale o prefixo, um número e o sufixo, com o tipo e a leitura de volta da linha.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdentifierVariableTable {
    pub prefix: &'static str,
    pub table: &'static str,
    pub suffix: &'static str,
    /// Com `Some`, o ERP lê de volta todas as variáveis menos as da chave primária e as dos
    /// campos da lista.
    pub returns_except: Option<Vec<&'static str>>,
    /// Campos cuja variável tem outro nome, como `NumPed` que vira `VSNumero`.
    pub renames: Vec<(&'static str, &'static str)>,
    /// Só os campos desses tipos viram variável, quando o ERP usa um prefixo por tipo de campo.
    /// Vazio vale por todos.
    pub types: Vec<crate::symbols::VarType>,
    /// Só os campos de usuário (`USU_*`) viram variável.
    pub user_fields: bool,
    /// Campos que não viram variável, porque o ERP não define o tipo deles nesse mecanismo.
    pub without: Vec<&'static str>,
}

/// Tabela que o identificador expõe. A regra lê qualquer campo dela, e o ERP só copia de volta
/// para o registro os campos de `returns`. Sem nenhum, a tabela é só de leitura, `ALL` vale por
/// todos e `USU_*` pelos campos de usuário.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdentifierTable {
    pub name: &'static str,
    pub returns: Vec<&'static str>,
}

impl IdentifierTable {
    /// O ERP copia o campo de volta depois da regra.
    pub fn returns_field(&self, field: &str) -> bool {
        let user = field
            .get(..4)
            .is_some_and(|p| p.eq_ignore_ascii_case("USU_"));
        self.returns.iter().any(|&f| {
            f.eq_ignore_ascii_case(field) || f.eq_ignore_ascii_case("ALL") || (f == "USU_*" && user)
        })
    }
}

impl Identifier {
    /// Endereço da página do identificador na documentação da Senior.
    pub fn url(&self) -> String {
        let page = match self.page {
            Some(page) => page.to_owned(),
            None => self.code.to_ascii_lowercase().replace('-', "_"),
        };
        format!("{DOCUMENTATION}gestaoempresarialerp/5.10.4/identificadores_regras/{page}")
    }
}

/// Identificadores fictícios que os testes carregam depois de cada catálogo, para os formatos que
/// nenhum identificador dele usa por enquanto.
#[cfg(test)]
const TEST_IDENTIFIERS: &str = include_str!("builtins/identificadores_teste.txt");
#[cfg(not(test))]
const TEST_IDENTIFIERS: &str = "";

/// Os catálogos de identificadores, um por versão do ERP, na ordem da versão. Cada arquivo descreve
/// o próprio formato no cabeçalho.
const CATALOG_FILES: &[(&str, &str)] = &[(
    "5.10.4.139",
    include_str!("builtins/identificadores/5.10.4.139.txt"),
)];

/// Um catálogo de versão mais antiga, só com os identificadores de teste, para os testes terem
/// entre o que escolher pelo `erpVersion` enquanto o servidor traz um catálogo só.
#[cfg(test)]
const TEST_CATALOG_FILES: &[(&str, &str)] = &[("5.0.0.0", "")];
#[cfg(not(test))]
const TEST_CATALOG_FILES: &[(&str, &str)] = &[];

/// Os identificadores de regra de uma versão do ERP, na ordem do código, e o índice pelo código em
/// maiúsculas.
#[derive(Debug)]
pub struct Catalog {
    pub version: &'static str,
    list: Vec<Identifier>,
    index: FxHashMap<String, usize>,
}

impl Catalog {
    fn parse(version: &'static str, text: &'static str) -> Catalog {
        let mut list: Vec<Identifier> = Vec::new();
        for line in text.lines().chain(TEST_IDENTIFIERS.lines()) {
            if line.starts_with('#') || line.trim().is_empty() {
                continue;
            }
            if line.starts_with(char::is_whitespace) {
                let identifier = list.last_mut().expect("variável fora de um identificador");
                let line = line.trim();
                if let Some(table) = line.strip_prefix('@') {
                    identifier.tables.push(parse_identifier_table(table));
                } else if let Some(table) = line.strip_prefix('$') {
                    identifier
                        .variable_tables
                        .push(parse_identifier_variable_table(table));
                } else {
                    identifier.variables.push(parse_identifier_variable(line));
                }
                continue;
            }
            let (code, rest) = line.split_once(' ').unwrap_or((line, ""));
            let (page, purpose) = match rest.strip_prefix('(').and_then(|r| r.split_once(')')) {
                Some((page, purpose)) => (Some(page), purpose.trim_start()),
                None => (None, rest),
            };
            list.push(Identifier {
                code,
                page,
                purpose,
                variables: Vec::new(),
                tables: Vec::new(),
                variable_tables: Vec::new(),
            });
        }
        let index = list
            .iter()
            .enumerate()
            .map(|(i, identifier)| (identifier.code.to_ascii_uppercase(), i))
            .collect();
        Catalog {
            version,
            list,
            index,
        }
    }

    /// Todos os identificadores do catálogo, na ordem do código.
    pub fn identifiers(&self) -> &[Identifier] {
        &self.list
    }

    /// Identificador pelo código, sem diferença de caixa.
    pub fn identifier(&self, code: &str) -> Option<&Identifier> {
        let i = *self.index.get(&code.to_ascii_uppercase())?;
        Some(&self.list[i])
    }
}

static CATALOGS: LazyLock<Vec<Catalog>> = LazyLock::new(|| {
    TEST_CATALOG_FILES
        .iter()
        .chain(CATALOG_FILES)
        .map(|&(version, text)| Catalog::parse(version, text))
        .collect()
});

/// A versão como números, para comparar `5.10.4.139` com `5.10.4.99`. `None` quando não está
/// nesse formato.
pub fn parse_erp_version(version: &str) -> Option<Vec<u32>> {
    let parts: Option<Vec<u32>> = version.split('.').map(|p| p.parse().ok()).collect();
    parts.filter(|p| p.len() == 4)
}

/// Qual das versões de `available` (em ordem crescente) vale para `wanted`. Vale a própria versão
/// ou a anterior mais próxima, porque o que uma versão tem continua até a próxima com catálogo. A
/// versão mais antiga que todas usa a primeira, e sem versão vale a mais nova.
fn choose_version(available: &[&str], wanted: Option<&str>) -> usize {
    let last = available.len() - 1;
    let Some(wanted) = wanted.and_then(parse_erp_version) else {
        return last;
    };
    available
        .iter()
        .rposition(|v| parse_erp_version(v).is_some_and(|v| v <= wanted))
        .unwrap_or(0)
}

/// O catálogo para a versão do ERP do `erpVersion` do `senior-lsp.json`, ou o da mais nova.
pub fn catalog(version: Option<&str>) -> &'static Catalog {
    let versions: Vec<&str> = CATALOGS.iter().map(|c| c.version).collect();
    &CATALOGS[choose_version(&versions, version)]
}

/// Os identificadores citados na diretiva `senior-lsp-identificador` de uma regra e as variáveis
/// que todos eles definem. Vazio quando a regra não tem a diretiva.
#[derive(Debug, Default)]
pub struct IdentifierScope {
    /// Os identificadores citados que estão no catálogo, na ordem da diretiva.
    pub identifiers: Vec<&'static Identifier>,
    /// As variáveis comuns a todos, pelo nome em maiúsculas, na ordem do primeiro identificador.
    variables: Vec<(String, IdentifierVariable)>,
    /// As tabelas que todos expõem, com os campos que todos expõem.
    tables: Vec<IdentifierTable>,
    /// Prefixo e sufixo, em maiúsculas, das variáveis de campo de uma tabela que só se sabe na
    /// execução (`*`) e das variáveis por número (`#`, com o `true`), comuns a todos, com a
    /// variável que vale por qualquer uma delas.
    patterns: Vec<(String, String, bool, IdentifierVariable)>,
    /// Todos os códigos citados estão no catálogo, e o dicionário de dados tem as tabelas de que
    /// eles criam uma variável por campo. Então um nome que não é variável deles não vem do
    /// identificador, e o compilador o cria como número.
    pub complete: bool,
    /// Todos os códigos citados estão no catálogo, sem olhar o dicionário.
    known: bool,
}

impl IdentifierScope {
    /// Os identificadores de `codes` e as variáveis comuns a todos eles. Uma variável que um deles
    /// não define, ou define com outro tipo, fica de fora, porque na execução por esse
    /// identificador ela não existe ou tem outro tipo. As variáveis de campo de tabela só entram
    /// com [`IdentifierScope::expand`], que tem o dicionário.
    pub fn new<'a>(codes: impl IntoIterator<Item = &'a str>) -> IdentifierScope {
        IdentifierScope::in_catalog(catalog(None), codes)
    }

    /// Como [`IdentifierScope::new`], com os identificadores do catálogo de uma versão do ERP.
    pub fn in_catalog<'a>(
        catalog: &'static Catalog,
        codes: impl IntoIterator<Item = &'a str>,
    ) -> IdentifierScope {
        let mut scope = IdentifierScope {
            complete: true,
            ..IdentifierScope::default()
        };
        for code in codes {
            match catalog.identifier(code) {
                Some(found) if !scope.identifiers.iter().any(|i| i.code == found.code) => {
                    scope.identifiers.push(found)
                }
                Some(_) => {}
                None => scope.complete = false,
            }
        }
        let Some((first, others)) = scope.identifiers.split_first() else {
            scope.complete = false;
            return scope;
        };
        scope.known = scope.complete;
        for table in &first.tables {
            let theirs: Option<Vec<&IdentifierTable>> = others
                .iter()
                .map(|other| {
                    other
                        .tables
                        .iter()
                        .find(|t| t.name.eq_ignore_ascii_case(table.name))
                })
                .collect();
            let Some(theirs) = theirs else {
                continue;
            };
            // Volta o campo que todos copiam de volta.
            let mut returns: Vec<&'static str> = Vec::new();
            for &field in table
                .returns
                .iter()
                .chain(theirs.iter().flat_map(|t| &t.returns))
            {
                let common =
                    table.returns_field(field) && theirs.iter().all(|t| t.returns_field(field));
                if common && !returns.iter().any(|f| f.eq_ignore_ascii_case(field)) {
                    returns.push(field);
                }
            }
            scope.tables.push(IdentifierTable {
                name: table.name,
                returns,
            });
        }
        scope.expand(&crate::dictionary::Dictionaries::default());
        scope
    }

    /// Refaz as variáveis comuns com as de campo de tabela, que saem de `dictionaries`. Sem a
    /// tabela no dicionário, as variáveis dela ficam de fora e o escopo deixa de ser completo.
    pub fn expand(&mut self, dictionaries: &crate::dictionary::Dictionaries) {
        let mut missing = false;
        let mut lists = self
            .identifiers
            .iter()
            .map(|i| identifier_variables(i, dictionaries, &mut missing));
        let Some(first) = lists.next() else {
            return;
        };
        let others: Vec<Vec<IdentifierVariable>> = lists.collect();
        // A tabela de execução não tem os campos no dicionário, e qualquer nome com o prefixo e o
        // sufixo vale. Nas variáveis por número, vale um número no meio. Fica o que todos têm.
        let wildcards = |identifier: &'static Identifier| {
            identifier
                .variable_tables
                .iter()
                .filter(|spec| matches!(spec.table, "*" | "#"))
                .map(|spec| {
                    let ty = match spec.types.as_slice() {
                        [ty] => Some(*ty),
                        _ => None,
                    };
                    (
                        spec.prefix.to_ascii_uppercase(),
                        spec.suffix.to_ascii_uppercase(),
                        spec.table == "#",
                        ty,
                        spec.returns_except.is_some(),
                    )
                })
        };
        self.patterns = match self.identifiers.split_first() {
            Some((first, others)) => wildcards(first)
                .filter(|pattern| others.iter().all(|other| wildcards(other).any(|p| &p == pattern)))
                .map(|(prefix, suffix, numbered, ty, returns)| {
                    let (middle, description) = if numbered {
                        ("<n>", "Uma variável para cada número, e quantas são depende dos dados ou da regra.")
                    } else {
                        (
                            "<nome>",
                            "Uma variável para cada nome que o ERP só conhece na execução, como o campo da tabela configurada ou a tag do documento recebido.",
                        )
                    };
                    let variable = IdentifierVariable {
                        name: Cow::Owned(format!("{prefix}{middle}{suffix}")),
                        ty,
                        returns,
                        description: Cow::Borrowed(description),
                    };
                    (prefix, suffix, numbered, variable)
                })
                .collect(),
            None => Vec::new(),
        };
        self.variables = first
            .into_iter()
            .filter(|variable| {
                others.iter().all(|other| {
                    other
                        .iter()
                        .any(|v| v.name.eq_ignore_ascii_case(&variable.name) && v.ty == variable.ty)
                })
            })
            .map(|v| (v.name.to_ascii_uppercase(), v))
            .collect();
        self.complete = self.known && !missing;
    }

    /// Tabela que todos os identificadores expõem, sem diferença de caixa.
    pub fn table(&self, name: &str) -> Option<&IdentifierTable> {
        self.tables
            .iter()
            .find(|t| t.name.eq_ignore_ascii_case(name))
    }

    /// As tabelas que todos os identificadores expõem.
    pub fn tables(&self) -> &[IdentifierTable] {
        &self.tables
    }

    pub fn is_empty(&self) -> bool {
        self.identifiers.is_empty()
    }

    /// Variável comum aos identificadores, sem diferença de caixa.
    /// Vale também pelas variáveis de campo de uma tabela que só se sabe na execução.
    pub fn variable(&self, name: &str) -> Option<&IdentifierVariable> {
        if self.variables.is_empty() && self.patterns.is_empty() {
            return None;
        }
        crate::with_upper(name, |key| {
            self.variables
                .iter()
                .find(|(upper, _)| upper == key)
                .map(|(_, v)| v)
                .or_else(|| {
                    self.patterns
                        .iter()
                        .find(|(prefix, suffix, numbered, _)| {
                            key.len() > prefix.len() + suffix.len()
                                && key.starts_with(prefix.as_str())
                                && key.ends_with(suffix.as_str())
                                && (!numbered
                                    || key[prefix.len()..key.len() - suffix.len()]
                                        .bytes()
                                        .all(|b| b.is_ascii_digit()))
                        })
                        .map(|(_, _, _, v)| v)
                })
        })
    }

    /// As variáveis comuns, na ordem do primeiro identificador.
    pub fn variables(&self) -> impl Iterator<Item = &IdentifierVariable> + '_ {
        self.variables.iter().map(|(_, v)| v)
    }
}

/// As variáveis do identificador, as do catálogo e depois as de campo de tabela. A do catálogo
/// vale antes da de campo com o mesmo nome, porque tem a descrição da documentação. `missing`
/// recebe `true` quando o dicionário não tem uma das tabelas.
fn identifier_variables(
    identifier: &Identifier,
    dictionaries: &crate::dictionary::Dictionaries,
    missing: &mut bool,
) -> Vec<IdentifierVariable> {
    let mut list = identifier.variables.clone();
    for spec in &identifier.variable_tables {
        if matches!(spec.table, "*" | "#") {
            continue;
        }
        let Some(table) = dictionaries.table(spec.table) else {
            *missing = true;
            continue;
        };
        for (position, field) in table.fields.iter().enumerate() {
            let Some(ty) = field.ty.variable_type() else {
                continue;
            };
            if !spec.types.is_empty() && !spec.types.contains(&ty) {
                continue;
            }
            if spec.user_fields && !field.name.to_ascii_uppercase().starts_with("USU_") {
                continue;
            }
            if spec
                .without
                .iter()
                .any(|f| f.eq_ignore_ascii_case(&field.name))
            {
                continue;
            }
            let renamed = spec
                .renames
                .iter()
                .find(|(from, _)| from.eq_ignore_ascii_case(&field.name))
                .map_or(field.name.as_str(), |&(_, to)| to);
            let name = format!("{}{renamed}{}", spec.prefix, spec.suffix);
            if list.iter().any(|v| v.name.eq_ignore_ascii_case(&name)) {
                continue;
            }
            let returns = spec.returns_except.as_ref().is_some_and(|except| {
                !table.primary_key.contains(&position)
                    && !except.iter().any(|f| f.eq_ignore_ascii_case(&field.name))
            });
            let description = format!(
                "{} (campo {}.{})",
                field.description.trim_end_matches('.'),
                spec.table,
                field.name
            );
            list.push(IdentifierVariable {
                name: Cow::Owned(name),
                ty: Some(ty),
                returns,
                description: Cow::Owned(description.trim_start().to_owned()),
            });
        }
    }
    list
}

/// Lê `PREFIXO TABELA [retorna [CAMPO;CAMPO]] [renomeia CAMPO>Nome;CAMPO>Nome]
/// [tipo TIPO;TIPO] [usu] [sufixo SUFIXO] [sem CAMPO;CAMPO]`, o que vem depois do `$`.
fn parse_identifier_variable_table(line: &'static str) -> IdentifierVariableTable {
    use crate::symbols::VarType;
    let mut parts = line.split(' ').peekable();
    let prefix = parts.next().unwrap_or_default();
    let table = parts.next().expect("tabela de variáveis sem a tabela");
    let mut returns_except = None;
    let mut renames = Vec::new();
    let mut types = Vec::new();
    let mut user_fields = false;
    let mut without = Vec::new();
    let mut suffix = "";
    while let Some(word) = parts.next() {
        match word {
            "usu" => user_fields = true,
            "sufixo" => suffix = parts.next().expect("sufixo sem o texto"),
            "retorna" => {
                let list = parts
                    .next_if(|p| !matches!(*p, "renomeia" | "tipo" | "usu" | "sufixo" | "sem"));
                returns_except = Some(list.map_or_else(Vec::new, |f| f.split(';').collect()));
            }
            "tipo" => {
                let list = parts.next().expect("tipo sem a lista");
                types = list
                    .split(';')
                    .map(|tipo| match tipo {
                        "alfa" => VarType::Alfa,
                        "numero" => VarType::Numero,
                        "data" => VarType::Data,
                        other => panic!("tipo desconhecido na tabela de variáveis: {other}"),
                    })
                    .collect();
            }
            "sem" => {
                without = parts.next().expect("sem sem a lista").split(';').collect();
            }
            "renomeia" => {
                let list = parts.next().expect("renomeia sem a lista");
                renames = list
                    .split(';')
                    .map(|pair| pair.split_once('>').expect("renomeação sem >"))
                    .collect();
            }
            other => panic!("palavra desconhecida na tabela de variáveis: {other}"),
        }
    }
    IdentifierVariableTable {
        prefix,
        table,
        suffix,
        returns_except,
        renames,
        types,
        user_fields,
        without,
    }
}

/// Lê `TABELA [CAMPO;CAMPO]`, o que vem depois do `@`.
fn parse_identifier_table(line: &'static str) -> IdentifierTable {
    let (name, returns) = match line.split_once(' ') {
        Some((name, fields)) => (name, fields.split(';').collect()),
        None => (line, Vec::new()),
    };
    IdentifierTable { name, returns }
}

/// Lê `Nome tipo [retorna] descrição`.
fn parse_identifier_variable(line: &'static str) -> IdentifierVariable {
    let (name, rest) = line.split_once(' ').unwrap_or((line, ""));
    let (ty, rest) = rest.split_once(' ').unwrap_or((rest, ""));
    let ty = match ty {
        "alfa" => Some(VarType::Alfa),
        "numero" => Some(VarType::Numero),
        "data" => Some(VarType::Data),
        "alfa|numero" => None,
        _ => panic!("tipo de variável de identificador desconhecido: {ty}"),
    };
    let (returns, description) = match rest.strip_prefix("retorna") {
        Some(after) if after.is_empty() || after.starts_with(' ') => (true, after.trim_start()),
        _ => (false, rest),
    };
    IdentifierVariable {
        name: Cow::Borrowed(name),
        ty,
        returns,
        description: Cow::Borrowed(description),
    }
}

/// Todos os identificadores de regra da versão mais nova, na ordem do código.
pub fn identifiers() -> &'static [Identifier] {
    catalog(None).identifiers()
}

/// Identificador de regra da versão mais nova pelo código, sem diferença de caixa.
pub fn identifier(code: &str) -> Option<&'static Identifier> {
    catalog(None).identifier(code)
}

/// Lê `Funcao Nome(Tipo [End] nome, ...);`. Comentários `/* */` no meio são ignorados.
fn parse_decl(line: &'static str) -> Option<Builtin> {
    let decl = line.trim();
    let rest = strip_prefix_ignore_case(decl, "funcao")?.trim_start();
    let open = rest.find('(')?;
    let close = rest.rfind(')')?;
    let name = rest[..open].trim();
    let mut params = Vec::new();
    for param in without_comments(&rest[open + 1..close]).split(',') {
        let words: Vec<&str> = param.split_whitespace().collect();
        let (ty, by_ref, param_name) = match words.as_slice() {
            [] => continue,
            [ty, name] => (*ty, false, *name),
            [ty, e, name] if e.eq_ignore_ascii_case("end") => (*ty, true, *name),
            _ => return None,
        };
        let ty = match ty.to_ascii_lowercase().as_str() {
            "alfa" => VarType::Alfa,
            "numero" => VarType::Numero,
            "data" => VarType::Data,
            _ => return None,
        };
        params.push(Param {
            ty,
            by_ref,
            name: param_name.to_owned(),
        });
    }
    Some(Builtin { name, decl, params })
}

fn without_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("/*") {
        out.push_str(&rest[..start]);
        rest = rest[start + 2..]
            .find("*/")
            .map_or("", |end| &rest[start + 2 + end + 2..]);
    }
    out.push_str(rest);
    out
}

fn strip_prefix_ignore_case<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let head = text.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| &text[prefix.len()..])
}

/// Decodifica `%XX` em bytes de UTF-8. Sequência inválida fica como está.
pub(crate) fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let Some(b) = text
                .get(i + 1..i + 3)
                .and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(b);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linha_da_variavel_de_identificador() {
        let v = parse_identifier_variable("VSVlrMov numero retorna Valor do movimento");
        assert_eq!(
            (&*v.name, v.ty, v.returns),
            ("VSVlrMov", Some(VarType::Numero), true)
        );
        assert_eq!(v.description, "Valor do movimento");
        // Só a palavra retorna inteira marca o retorno.
        let v = parse_identifier_variable("VSObs alfa retornado pela rotina");
        assert!(!v.returns);
        assert_eq!(v.description, "retornado pela rotina");
        let v = parse_identifier_variable("VSMis alfa|numero Tipo conforme o ponto");
        assert_eq!(
            (v.ty, v.description.as_ref()),
            (None, "Tipo conforme o ponto")
        );
        let v = parse_identifier_variable("VSDat data retorna");
        assert!(v.returns && v.description.is_empty() && v.ty == Some(VarType::Data));
    }

    #[test]
    fn escopo_dos_identificadores() {
        let nomes = |scope: &IdentifierScope| {
            scope
                .variables()
                .map(|v| v.name.to_string())
                .collect::<Vec<_>>()
        };
        let um = IdentifierScope::new(["cpr-420aproc01"]);
        assert!(um.complete && !um.is_empty());
        assert_eq!(nomes(&um).len(), 8);
        assert_eq!(
            um.variable("vscodemp").and_then(|v| v.ty),
            Some(VarType::Numero)
        );
        // Com dois, só as variáveis que os dois definem com o mesmo tipo.
        let dois = IdentifierScope::new(["CPR-420APROC01", "EST-220COEMB01", "CPR-420APROC01"]);
        assert_eq!(dois.identifiers.len(), 2);
        assert_eq!(nomes(&dois), ["VSCODEMP"]);
        let tipos = IdentifierScope::new(["CHA-900BCCDE01", "EST-210QTRAN03"]);
        assert!(tipos.variable("VSCODETG").is_none());
        // Um código fora do catálogo deixa o escopo incompleto, com as variáveis dos conhecidos.
        let fora = IdentifierScope::new(["CPR-420APROC01", "CPR-999NOVO001"]);
        assert!(!fora.complete);
        assert_eq!(nomes(&fora).len(), 8);
        let nenhum = IdentifierScope::new([]);
        assert!(nenhum.is_empty() && !nenhum.complete && nenhum.variable("VSCODEMP").is_none());
        // As tabelas expostas comuns, com a lista de campos quando o identificador a restringe.
        let tabelas = |s: &IdentifierScope| s.tables().iter().map(|t| t.name).collect::<Vec<_>>();
        let alcid = IdentifierScope::new(["CPR-440ALCID01"]);
        assert_eq!(tabelas(&alcid), ["E440IPC", "E440ISC", "E440PCD"]);
        // Sem lista, a tabela é só de leitura.
        assert!(alcid.table("e440ipc").unwrap().returns.is_empty());
        let dois = IdentifierScope::new(["CPR-440ALCID01", "CPR-440CALSB01"]);
        assert_eq!(tabelas(&dois), ["E440IPC"]);
        let pesos = IdentifierScope::new(["VEN-140ALPES01"]);
        let e140ipv = pesos.table("E140IPV").unwrap();
        assert_eq!(e140ipv.returns, ["PESLIQ", "PESBRU"]);
        assert!(e140ipv.returns_field("pesliq") && !e140ipv.returns_field("CodEmp"));
        let todos = IdentifierTable {
            name: "E140IPV",
            returns: vec!["ALL"],
        };
        assert!(todos.returns_field("CodEmp"));
        // A tabela que só se sabe na execução vale qualquer campo entre o prefixo e o sufixo, sem
        // tipo.
        let integracao = IdentifierScope::new(["ZZZ-000TABEX01"]);
        let novo = integracao.variable("VSCodEmp_Nov").unwrap();
        assert_eq!((novo.ty, novo.returns), (None, false));
        assert!(integracao.variable("vsqtdest_ant").is_some());
        assert!(
            integracao.variable("VS_Nov").is_none()
                && integracao.variable("VSCodEmp_Atu").is_none()
        );
        assert!(integracao.variable("VSNomTab").is_some());
        assert!(
            IdentifierScope::new(["ZZZ-000TABEX01", "CPR-420APROC01"])
                .variable("VSCodEmp_Nov")
                .is_none()
        );
        // Na variável por número, só vale um número entre o prefixo e o sufixo, com o tipo e a
        // leitura de volta da linha.
        let modelo = IdentifierScope::new(["ZZZ-000NUMER02"]);
        let cp = modelo.variable("VSCodCp12").unwrap();
        assert_eq!(
            (cp.ty, cp.returns),
            (Some(crate::symbols::VarType::Alfa), false)
        );
        assert!(modelo.variable("VSCodCpX").is_none() && modelo.variable("VSCodCp").is_none());
        // No curinga, qualquer meio vale, e o tipo da linha também.
        let tags = IdentifierScope::new(["ZZZ-000CURIN01"]);
        let tag = tags.variable("CPRA_infNFe_ide_cUF").unwrap();
        assert_eq!(
            (tag.ty, tag.returns),
            (Some(crate::symbols::VarType::Alfa), false)
        );
        assert!(tags.variable("CPRA_").is_none());
        let descricoes = IdentifierScope::new(["ZZZ-000NUMER01"]);
        assert_eq!(descricoes.variable("VValor3").unwrap().ty, None);
        let pedido = IdentifierScope::new(["VEN-120SUSPE01"]);
        let e120ped = pedido.table("E120PED").unwrap();
        assert!(e120ped.returns_field("usu_exemplo") && !e120ped.returns_field("SitPed"));
        assert!(!e120ped.returns_field("USU"));
        assert!(pesos.table("E140NFV").is_none());
        // Dois que expõem a mesma tabela copiam de volta só o campo que os dois copiam, uma vez.
        let um = IdentifierScope::new(["ZZZ-000TABRE01"]);
        assert_eq!(um.table("E999REF").unwrap().returns, ["CodRef", "NomRef"]);
        let dois = IdentifierScope::new(["ZZZ-000TABRE01", "ZZZ-000TABRE02"]);
        assert_eq!(dois.table("E999REF").unwrap().returns, ["NomRef"]);
        // Dos curingas, fica o que os dois têm.
        assert!(dois.variable("VZCodRef_Fim").is_some());
        assert!(dois.variable("VWCodRef_Sem").is_none() && dois.variable("VN1_Qtd").is_none());
        // Na variável por número com sufixo, o número fica entre o prefixo e o sufixo.
        assert!(um.variable("VN12_Qtd").is_some());
        assert!(um.variable("VNx_Qtd").is_none() && um.variable("VN12_Qtdx").is_none());
    }

    #[test]
    fn linha_da_tabela_de_variaveis() {
        let t = parse_identifier_variable_table("VS E085CLI retorna UsuCad;HorCad");
        assert_eq!((t.prefix, t.table), ("VS", "E085CLI"));
        assert_eq!(t.returns_except, Some(vec!["UsuCad", "HorCad"]));
        assert_eq!(
            parse_identifier_variable_table("VS E095HFO retorna").returns_except,
            Some(vec![])
        );
        assert_eq!(
            parse_identifier_variable_table("OCT E119OCT").returns_except,
            None
        );
        let r = parse_identifier_variable_table("VS E120PED renomeia NumPed>Numero;SeqIpd>SeqIte");
        assert_eq!(r.renames, [("NumPed", "Numero"), ("SeqIpd", "SeqIte")]);
        assert_eq!(r.returns_except, None);
        let r = parse_identifier_variable_table("VS E085CLI retorna UsuCad renomeia CodCli>Codigo");
        assert_eq!(r.returns_except, Some(vec!["UsuCad"]));
        assert_eq!(r.renames, [("CodCli", "Codigo")]);
        let t = parse_identifier_variable_table("EctD E094ECT retorna tipo data;numero");
        assert_eq!(t.returns_except, Some(vec![]));
        assert_eq!(
            t.types,
            [
                crate::symbols::VarType::Data,
                crate::symbols::VarType::Numero
            ]
        );
        assert!(
            parse_identifier_variable_table("VS E120PED")
                .types
                .is_empty()
        );
        let u = parse_identifier_variable_table("VS E120IPD retorna usu");
        assert!(u.user_fields && u.returns_except == Some(vec![]));
        let s = parse_identifier_variable_table("VS * retorna sufixo _Nov");
        assert_eq!(
            (s.table, s.suffix, s.returns_except),
            ("*", "_Nov", Some(vec![]))
        );
        assert_eq!(parse_identifier_variable_table("VS E120PED").suffix, "");
        assert!(!parse_identifier_variable_table("VS E120PED").user_fields);
        let clientes = identifier("GER-085CADAS01").unwrap();
        assert!(clientes.variables.is_empty());
        assert_eq!(clientes.variable_tables[0].table, "E085CLI");
    }

    /// Dicionário com a E085CLI de exemplo, chave CodCli.
    fn dicionario_de_clientes() -> crate::dictionary::Dictionaries {
        use crate::tbs::{Dictionary, Field, FieldKind, FieldType, Table};
        let field = |name: &str, kind: FieldKind, size: u32| Field {
            name: name.to_owned(),
            ty: FieldType {
                kind,
                size,
                ..FieldType::default()
            },
            description: format!("Descrição de {name}."),
            ..Field::default()
        };
        let table = Table {
            name: "E085CLI".to_owned(),
            fields: vec![
                field("CodCli", FieldKind::Number, 9),
                field("TipCli", FieldKind::Text, 1),
                field("DatCad", FieldKind::Date, 0),
                field("UsuCad", FieldKind::Number, 9),
                field("FotCli", FieldKind::Image, 0),
            ],
            primary_key: vec![0],
            ..Table::default()
        };
        crate::dictionary::Dictionaries {
            production: Some(std::sync::Arc::new(Dictionary {
                tables: vec![table],
                ..Dictionary::default()
            })),
            test: None,
        }
    }

    #[test]
    fn variaveis_de_campo_de_tabela() {
        let mut clientes = IdentifierScope::new(["GER-085CADAS01"]);
        // Sem o dicionário, as variáveis da tabela não existem e o escopo fica incompleto.
        assert!(!clientes.complete && clientes.variable("VSCodCli").is_none());
        clientes.expand(&dicionario_de_clientes());
        assert!(clientes.complete);
        let resumo: Vec<_> = clientes
            .variables()
            .map(|v| (&*v.name, v.ty, v.returns))
            .collect();
        // Imagem fica de fora, o alfa de um caractere é alfa, e não voltam a chave nem UsuCad.
        assert_eq!(
            resumo,
            [
                ("VSCodCli", Some(VarType::Numero), false),
                ("VSTipCli", Some(VarType::Alfa), true),
                ("VSDatCad", Some(VarType::Data), true),
                ("VSUsuCad", Some(VarType::Numero), false),
            ]
        );
        assert_eq!(
            clientes.variable("vstipcli").unwrap().description,
            "Descrição de TipCli (campo E085CLI.TipCli)"
        );
        // A variável do catálogo vale antes da de campo com o mesmo nome.
        let mut itens = IdentifierScope::new(["ZZZ-000CAMPO01"]);
        itens.expand(&dicionario_de_clientes());
        assert!(!itens.complete);
        let codemp = itens.variable("VSCODEMP").unwrap();
        assert_eq!(codemp.description, "Código da empresa do registro");
        // O campo renomeado vira a variável com o outro nome.
        let mut identifier = identifier("GER-085CADAS01").unwrap().clone();
        identifier.variable_tables[0].renames = vec![("codcli", "Codigo")];
        let mut missing = false;
        let nomes: Vec<String> =
            identifier_variables(&identifier, &dicionario_de_clientes(), &mut missing)
                .into_iter()
                .map(|v| v.name.into_owned())
                .collect();
        assert!(nomes.contains(&"VSCodigo".to_owned()) && !nomes.contains(&"VSCodCli".to_owned()));
        // Com tipo, só os campos daquele tipo viram variável.
        identifier.variable_tables[0].types = vec![crate::symbols::VarType::Alfa];
        let de_tabela: Vec<_> =
            identifier_variables(&identifier, &dicionario_de_clientes(), &mut missing)
                .into_iter()
                .filter(|v| v.name.starts_with("VS"))
                .collect();
        assert!(!de_tabela.is_empty());
        assert!(
            de_tabela
                .iter()
                .all(|v| v.ty == Some(crate::symbols::VarType::Alfa))
        );
        // Com usu, só os campos de usuário viram variável.
        identifier.variable_tables[0].types.clear();
        identifier.variable_tables[0].user_fields = true;
        let de_usuario: Vec<String> =
            identifier_variables(&identifier, &dicionario_de_clientes(), &mut missing)
                .into_iter()
                .map(|v| v.name.into_owned())
                .filter(|n| n.starts_with("VS"))
                .collect();
        assert!(
            de_usuario
                .iter()
                .all(|n| n.to_ascii_uppercase().starts_with("VSUSU_"))
        );
        assert!(
            !de_usuario
                .iter()
                .any(|n| n == "VSCodCli" || n == "VSUsuCad")
        );
        // Com sem, os campos da lista não viram variável.
        identifier.variable_tables[0].user_fields = false;
        identifier.variable_tables[0].without = vec!["codcli"];
        let sem_codigo: Vec<String> =
            identifier_variables(&identifier, &dicionario_de_clientes(), &mut missing)
                .into_iter()
                .map(|v| v.name.into_owned())
                .collect();
        assert!(
            !sem_codigo
                .iter()
                .any(|n| n == "VSCodigo" || n == "VSCodCli")
        );
        assert!(sem_codigo.iter().any(|n| n == "VSUsuCad"));
        // Com outro identificador sem a tabela, só ficam as variáveis comuns.
        let mut dois = IdentifierScope::new(["GER-085CADAS01", "GER-085CLICA01"]);
        dois.expand(&dicionario_de_clientes());
        assert!(dois.complete && dois.variables().next().is_none());
    }

    #[test]
    fn escolha_da_versao_do_erp() {
        let versoes = ["5.10.4.139", "5.10.4.142"];
        // Sem versão, ou com uma que não está no formato, vale a mais nova.
        assert_eq!(choose_version(&versoes, None), 1);
        assert_eq!(choose_version(&versoes, Some("lixo")), 1);
        // A própria versão, ou a anterior mais próxima.
        assert_eq!(choose_version(&versoes, Some("5.10.4.139")), 0);
        assert_eq!(choose_version(&versoes, Some("5.10.4.141")), 0);
        assert_eq!(choose_version(&versoes, Some("5.10.4.142")), 1);
        assert_eq!(choose_version(&versoes, Some("5.10.5.1")), 1);
        // A comparação é por número, não por texto.
        assert_eq!(
            choose_version(&["5.10.4.99", "5.10.4.139"], Some("5.10.4.100")),
            0
        );
        // Mais antiga que todas, vale a primeira.
        assert_eq!(choose_version(&versoes, Some("5.10.4.134")), 0);
        assert_eq!(parse_erp_version("5.10.4"), None);
        // Os catálogos de verdade, depois do de teste, mais antigo.
        assert_eq!(catalog(Some("5.10.4.134")).version, "5.0.0.0");
        assert_eq!(catalog(Some("4.0.0.0")).version, "5.0.0.0");
        assert_eq!(catalog(Some("5.10.4.139")).version, "5.10.4.139");
        assert_eq!(catalog(None).version, "5.10.4.139");
    }

    #[test]
    fn catalogo_de_identificadores() {
        let todos = identifiers();
        // Os 1687 do catálogo da 5.10.4.139 e os 8 de teste.
        assert_eq!(todos.len(), 1695);
        // Na ordem do código, sem repetir, e cada um com variável ou tabela.
        assert!(todos.windows(2).all(|w| w[0].code < w[1].code));
        assert!(todos.iter().all(|i| {
            let vazio =
                i.variables.is_empty() && i.variable_tables.is_empty() && i.tables.is_empty();
            !vazio && !i.purpose.is_empty()
        }));
        let aprovacao = identifier("cpr-420aproc01").unwrap();
        assert_eq!(aprovacao.code, "CPR-420APROC01");
        let nomes: Vec<_> = aprovacao
            .variables
            .iter()
            .map(|v| (&*v.name, v.ty, v.returns))
            .collect();
        assert_eq!(nomes[0], ("VSCODEMP", Some(VarType::Numero), false));
        assert_eq!(nomes[4], ("VSTNSPRO", Some(VarType::Alfa), false));
        assert_eq!(nomes.last(), Some(&("VSEXIAPR", Some(VarType::Alfa), true)));
        assert!(
            aprovacao.variables[7]
                .description
                .starts_with("Indicativo se exige aprovação")
        );
        assert_eq!(
            aprovacao.url(),
            "https://documentacao.senior.com.br/gestaoempresarialerp/5.10.4/identificadores_regras/cpr_420aproc01"
        );
        // A página que não segue o código vem do arquivo.
        assert!(
            identifier("INT-000MESC001")
                .unwrap()
                .url()
                .ends_with("/int-000mesc001")
        );
        assert!(identifier("CPR-999XXXXX01").is_none());
        // A data vem como tipo próprio.
        assert!(
            todos
                .iter()
                .flat_map(|i| &i.variables)
                .any(|v| v.ty == Some(VarType::Data))
        );
    }

    #[test]
    fn lista_as_funcoes_na_ordem_dos_arquivos() {
        let nomes: Vec<&str> = all(Context::Rule).take(3).map(|b| b.name).collect();
        assert_eq!(
            nomes,
            [
                "ExecutaRegraRecursiva",
                "ConverteDataToDB",
                "ConverteDataBanco"
            ]
        );
        assert!(all(Context::Rule).all(|b| lookup(b.name, Context::Rule).is_some()));
        assert!(all(Context::Rule).count() < all(Context::Sgi).count());
    }

    #[test]
    fn le_todas_as_declaracoes() {
        assert_eq!(TABLE.builtins.len(), 899 + 257);
        let f = lookup("intparaalfa", Context::Rule).unwrap();
        assert_eq!(f.name, "IntParaAlfa");
        assert_eq!(
            f.params,
            [
                Param {
                    ty: VarType::Numero,
                    by_ref: false,
                    name: "Origem".to_owned()
                },
                Param {
                    ty: VarType::Alfa,
                    by_ref: true,
                    name: "Retorno".to_owned()
                },
            ]
        );
    }

    #[test]
    fn parametro_com_nome_reservado_e_comentario() {
        let f = lookup("VerificaDiaUtil", Context::Rule).unwrap();
        assert_eq!(f.params[0].name, "Data");
        let f = lookup("ExecProg", Context::Rule).unwrap();
        assert_eq!(f.params.len(), 3);
        assert_eq!(f.params[2].name, "pEsperar");
    }

    #[test]
    fn funcao_de_sgi_so_na_tela() {
        assert!(lookup("AbrirTelaSGI", Context::Rule).is_none());
        assert!(lookup("AbrirTelaSGI", Context::Sgi).is_some());
        assert!(lookup("IntParaAlfa", Context::Sgi).is_some());
        assert!(lookup("InsClauSQLWhere", Context::Sgi).is_none());
        assert!(lookup("InsClauSQLWhere", Context::Report).is_some());
        assert!(lookup("AlteraControle", Context::Report).is_some());
        assert!(lookup("AlteraControle", Context::Rule).is_none());
        assert!(lookup("AbrirTelaSGI", Context::Report).is_none());
        assert!(lookup("IntParaAlfa", Context::Report).is_some());
        assert_eq!(
            converted("converteparamaiusculo2"),
            Some("ConverteParaMaiusculo")
        );
    }

    #[test]
    fn contexto_pela_pasta() {
        let ctx = |s| Context::from_uri(s);
        assert_eq!(ctx("file:///c/regras/REGRA1.LSP/Rule.txt"), Context::Rule);
        assert_eq!(
            ctx("file:///c/Formul%C3%A1rios%20SGI/interface/X/rule.txt"),
            Context::Sgi
        );
        assert_eq!(
            ctx("file:///c/Formulários SGI/window/X/rule.txt"),
            Context::Sgi
        );
        assert_eq!(
            ctx("file:///c/Web%20Services/interno/X/Rule.txt"),
            Context::Rule
        );
        assert_eq!(
            ctx("file:///c/Modelos/CCCC001.GER/Cabecalho.json"),
            Context::Report
        );
    }

    #[test]
    fn toda_pagina_da_documentacao_e_de_uma_funcao_conhecida() {
        for (name, path) in DOCUMENTATION_PAGES.iter() {
            assert!(TABLE.index.contains_key(name), "{name} não é função do ERP");
            assert!(
                path.is_ascii() && !path.contains(' ') && !path.starts_with('/'),
                "{name}: {path}"
            );
        }
        assert!(DOCUMENTATION_PAGES.len() > 700);
        assert_eq!(
            documentation("sql_criar").as_deref(),
            Some(
                "https://documentacao.senior.com.br/tecnologia/5.10.4/lsp/funcoes/sql-em-regra/sql_criar.htm"
            )
        );
        assert!(documentation("NaoExiste").is_none());
    }
}
