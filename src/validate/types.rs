//! Erros de tipo entre alfa e número, pela tabela de símbolos.
//!
//! O tipo de um nome sai do `definir` dele, no arquivo ou numa regra anterior do formulário SGI. Nome
//! sem `definir` tem tipo desconhecido e nunca gera erro. O compilador cria esse nome como número,
//! mas antes pergunta ao ERP, que responde com variáveis próprias de cada lugar, como as `VS` do
//! identificador, os campos da tabela na tela SGI e o `ValStr` do relatório, e essa lista o servidor
//! não tem. Data conta como número. Dentro da função, um parâmetro alfa, com ou sem `end`, também se
//! comporta como número, e só na chamada ele é alfa.
//! O apóstrofo (`'c'`) vale como alfa na atribuição alfa e é o código do caractere numa conta,
//! então fica de fora.
//!
//! Só entram os casos conferidos no compilador. Na atribuição alfa o lado direito é uma lista de
//! operandos alfa ligados por `+`, e número, parênteses ou outro operador dão erro. Na atribuição
//! numérica, string ou variável alfa numa conta com `+ - * / e ou` dão erro, mas entre parênteses
//! ou depois de um `-` compilam (e valem 0). Comparação de alfa com número, `+` de alfa numa
//! comparação, duas strings comparadas e chamada de função com parâmetro de tipo ou número errado
//! também dão erro.

use crate::SyntaxKind::*;
use crate::builtins::{self, Context};
use crate::form::Inherited;
use crate::symbols::{DefKind, Symbols, VarType};
use crate::{NodeId, Tree};
use text_size::TextRange;

use super::{Check, CheckKind, operator_token};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ty {
    Alfa,
    Num,
    Unknown,
}

/// O que o validador de tipos consulta para saber o tipo de um nome. É a tabela do arquivo e, para
/// nome sem `definir` aqui, as variáveis das regras anteriores do formulário SGI.
pub(super) struct Scope<'a> {
    pub(super) symbols: &'a Symbols,
    pub(super) text: &'a str,
    pub(super) inherited: &'a Inherited,
    pub(super) context: Context,
    /// Colunas do SQL dos cursores, para o tipo de `cur.CAMPO`.
    pub(super) sql: &'a super::sql::Sources,
}

pub(super) fn check(
    tree: &Tree,
    scope: &Scope,
    context: Context,
    node: NodeId,
    checks: &mut Vec<Check>,
) {
    match tree.kind(node) {
        Assign => {
            let mut children = tree.children(node);
            let (Some(lhs), Some(rhs)) = (children.next(), children.next()) else {
                return;
            };
            if tree.kind(lhs) != NameRef {
                return;
            }
            match name_type(tree, scope, lhs) {
                Ty::Alfa => alfa_rhs(tree, scope, rhs, checks),
                Ty::Num => numeric_rhs(tree, scope, rhs, checks),
                Ty::Unknown => false,
            };
        }
        BinaryExpr if is_relational(tree, node) => {
            let mut children = tree.children(node);
            let (Some(l), Some(r)) = (children.next(), children.next()) else {
                return;
            };
            let types = (leaf_type(tree, scope, l), leaf_type(tree, scope, r));
            if is_string(tree, l) && is_string(tree, r) {
                push(tree, checks, CheckKind::TwoStringLiterals, r, None);
            } else if matches!(types, (Ty::Alfa, Ty::Num) | (Ty::Num, Ty::Alfa)) {
                push(tree, checks, CheckKind::NumberAndAlfa, r, None);
            } else if let Some(op) =
                concatenation(tree, scope, l).or_else(|| concatenation(tree, scope, r))
            {
                checks.push(Check {
                    kind: CheckKind::AlfaOperatorInComparison,
                    range: tree.tokens().range(op),
                    name: None,
                    label: None,
                });
            }
        }
        CallExpr => call(tree, scope, context, node, checks),
        _ => {}
    }
}

/// Lado direito de atribuição alfa. Para no primeiro erro, como o compilador.
///
/// Uma soma de milhares de termos vira uma árvore com um nível por termo, e uma função recursiva
/// estourava a pilha (perto de 16 mil termos com o 1 MB de pilha do Windows). A descida usa uma
/// pilha própria, na mesma ordem: a esquerda inteira, depois o operador, depois a direita.
fn alfa_rhs(tree: &Tree, scope: &Scope, node: NodeId, checks: &mut Vec<Check>) -> bool {
    enum Step {
        Visit(NodeId),
        /// A esquerda da soma já foi vista sem erro. Falta o operador e a direita.
        AfterLeft(NodeId, NodeId),
    }
    let mut push = |kind, range| {
        checks.push(Check {
            kind,
            range,
            name: None,
            label: None,
        });
        true
    };
    let mut stack = vec![Step::Visit(node)];
    while let Some(step) = stack.pop() {
        match step {
            Step::Visit(n) => match tree.kind(n) {
                BinaryExpr => {
                    let mut children = tree.children(n);
                    if let (Some(l), Some(r)) = (children.next(), children.next()) {
                        stack.push(Step::AfterLeft(n, r));
                        stack.push(Step::Visit(l));
                    }
                }
                ParenExpr => {
                    let first = tree.token_range(n).start;
                    return push(CheckKind::AlfaAndNumber, tree.tokens().range(first));
                }
                Literal | NameRef | FieldExpr if leaf_type(tree, scope, n) == Ty::Num => {
                    return push(CheckKind::AlfaAndNumber, tree.text_range(n));
                }
                _ => {}
            },
            Step::AfterLeft(n, r) => {
                let Some(op) = operator_token(tree, n) else {
                    continue;
                };
                if tree.tokens().kind(op) != Plus {
                    return push(CheckKind::AlfaOperator, tree.tokens().range(op));
                }
                stack.push(Step::Visit(r));
            }
        }
    }
    false
}

/// Lado direito de atribuição numérica, descendo só pelas contas com `+ - * /`. Desce com uma
/// pilha própria, da esquerda para a direita, pelo mesmo motivo do [`alfa_rhs`].
fn numeric_rhs(tree: &Tree, scope: &Scope, node: NodeId, checks: &mut Vec<Check>) -> bool {
    let mut stack = vec![node];
    while let Some(n) = stack.pop() {
        match tree.kind(n) {
            BinaryExpr => {
                let arithmetic = operator_token(tree, n).is_some_and(|op| {
                    matches!(
                        tree.tokens().kind(op),
                        Plus | Minus | Star | Slash | EKw | OuKw
                    )
                });
                if arithmetic {
                    let children: Vec<NodeId> = tree.children(n).collect();
                    stack.extend(children.into_iter().rev());
                }
            }
            Literal | NameRef | FieldExpr if leaf_type(tree, scope, n) == Ty::Alfa => {
                push(tree, checks, CheckKind::NumberAndAlfa, n, None);
                return true;
            }
            _ => {}
        }
    }
    false
}

/// Chamada de função do arquivo, contra os parâmetros do `definir funcao`, ou da `funcao` se
/// não houver `definir funcao`.
fn call(tree: &Tree, scope: &Scope, context: Context, node: NodeId, checks: &mut Vec<Check>) {
    let mut children = tree.children(node);
    let (Some(callee), Some(args)) = (children.next(), children.next()) else {
        return;
    };
    if tree.kind(callee) != NameRef {
        return;
    }
    let name = &scope.text[tree.text_range(callee)];
    // Num modelo de relatório, uma função definida em mais de uma regra deixa em dúvida qual
    // assinatura vale, então a chamada não é conferida.
    if context == Context::Report && scope.inherited.get(name).is_some_and(|d| d.rules > 1) {
        return;
    }
    let Some(reference) = scope.symbols.reference_at(tree.text_range(callee)) else {
        if let Some(builtin) = builtins::lookup(name, context) {
            external_call(tree, scope, &builtin.params, callee, args, checks);
        } else if let Some(function) = scope.inherited.get(name) {
            external_call(tree, scope, &function.params, callee, args, checks);
        }
        return;
    };
    // Com `definir funcao` repetido só vale o primeiro (SEN107), e as outras declarações não
    // entram na conferência.
    let defs = || {
        let mut first_decl_seen = false;
        reference
            .targets
            .iter()
            .map(|&t| &scope.symbols.definitions[t])
            .filter(move |d| {
                let decl = tree.kind(d.node) == FuncDecl;
                let skip = decl && first_decl_seen;
                first_decl_seen |= decl;
                !skip
            })
    };
    if !reference
        .targets
        .iter()
        .all(|&t| scope.symbols.definitions[t].kind == DefKind::Function)
    {
        return;
    }
    // Com `definir funcao` e `funcao` em número diferente de parâmetros, não se sabe contra qual
    // o compilador confere, então a chamada fica sem conferência.
    let counts: Vec<usize> = defs()
        .filter_map(|d| tree.children(d.node).find(|&c| tree.kind(c) == ParamList))
        .map(|list| tree.children(list).count())
        .collect();
    if counts.windows(2).any(|w| w[0] != w[1]) {
        return;
    }
    let def = defs()
        .find(|d| tree.kind(d.node) == FuncDecl)
        .or_else(|| defs().next());
    let Some(list) = def.and_then(|d| tree.children(d.node).find(|&c| tree.kind(c) == ParamList))
    else {
        return;
    };
    let params: Vec<NodeId> = tree.children(list).collect();
    let args: Vec<NodeId> = tree.children(args).collect();
    if args.len() > params.len() {
        push(tree, checks, CheckKind::TooManyArguments, callee, None);
        return;
    }
    if args.len() < params.len() {
        push(tree, checks, CheckKind::TooFewArguments, callee, None);
        return;
    }
    for (&arg, &param) in args.iter().zip(&params) {
        // O mesmo tipo que a definição do parâmetro guarda, lido direto do nó, sem procurar a
        // definição na lista toda. Só o parâmetro com nome vira definição.
        let expected = tree
            .children(param)
            .any(|c| tree.kind(c) == Name)
            .then(|| crate::symbols::var_type(tree, param))
            .flatten();
        let by_ref = tree
            .elements(param)
            .any(|e| matches!(e, crate::Element::Token(t) if tree.tokens().kind(t) == EndKw));
        let kind = match (expected, leaf_type(tree, scope, arg)) {
            (Some(VarType::Numero | VarType::Data), Ty::Alfa) => CheckKind::AlfaArgument,
            (Some(VarType::Alfa), Ty::Num) => CheckKind::NumberArgument,
            _ if by_ref && tree.kind(arg) == Literal => CheckKind::ConstantInEndParameter,
            _ => continue,
        };
        let name = tree.children(param).find(|&c| tree.kind(c) == Name);
        push(tree, checks, kind, arg, name);
        return;
    }
}

/// `+` entre dois operandos alfa, que não vale dentro de comparação.
fn concatenation(tree: &Tree, scope: &Scope, node: NodeId) -> Option<usize> {
    if tree.kind(node) != BinaryExpr {
        return None;
    }
    let op = operator_token(tree, node).filter(|&op| tree.tokens().kind(op) == Plus)?;
    tree.children(node)
        .all(|c| leaf_type(tree, scope, c) == Ty::Alfa)
        .then_some(op)
}

/// Chamada de função de fora do arquivo, do ERP ou de outra regra do formulário SGI.
fn external_call(
    tree: &Tree,
    scope: &Scope,
    params: &[builtins::Param],
    callee: NodeId,
    args: NodeId,
    checks: &mut Vec<Check>,
) {
    let args: Vec<NodeId> = tree.children(args).collect();
    if args.len() != params.len() {
        let kind = if args.len() > params.len() {
            CheckKind::TooManyArguments
        } else {
            CheckKind::TooFewArguments
        };
        push(tree, checks, kind, callee, None);
        return;
    }
    for (&arg, param) in args.iter().zip(params) {
        let kind = match (param.ty, leaf_type(tree, scope, arg)) {
            (VarType::Numero | VarType::Data, Ty::Alfa) => CheckKind::AlfaArgument,
            (VarType::Alfa, Ty::Num) => CheckKind::NumberArgument,
            // O parâmetro `end` devolve o valor, então o compilador exige uma variável.
            _ if param.by_ref && tree.kind(arg) == Literal => CheckKind::ConstantInEndParameter,
            _ => continue,
        };
        checks.push(Check {
            kind,
            range: tree.text_range(arg),
            name: None,
            label: Some(param.name.clone()),
        });
        return;
    }
}

fn push(tree: &Tree, checks: &mut Vec<Check>, kind: CheckKind, node: NodeId, name: Option<NodeId>) {
    checks.push(Check {
        kind,
        range: tree.text_range(node),
        name,
        label: None,
    });
}

/// Tipo de uma expressão que pode ir sozinha no lado direito de uma atribuição, ou `None` quando
/// ela não pode ou o tipo de alguma parte não é conhecido.
///
/// A atribuição alfa só aceita textos, variáveis alfa e apóstrofos somados com `+`, sem
/// parênteses. A numérica aceita contas, com parênteses e sinal, e não aceita comparação nem `e`
/// e `ou` soltos. Data conta como número, que é como o compilador trata.
pub(super) fn assignable(tree: &Tree, scope: &Scope, node: NodeId) -> Option<VarType> {
    #[derive(Clone, Copy, PartialEq)]
    enum Part {
        Alfa,
        Num,
        /// Apóstrofo, que vale como texto numa soma de textos e como número numa conta.
        Char,
    }
    // Avaliada de baixo para cima com uma pilha própria, pelo mesmo motivo do [`alfa_rhs`].
    enum Step {
        Visit(NodeId),
        Unary,
        Binary(NodeId),
    }
    let numeric = |p: Part| (p != Part::Alfa).then_some(Part::Num);
    let mut values: Vec<Option<Part>> = Vec::new();
    let mut stack = vec![Step::Visit(node)];
    while let Some(step) = stack.pop() {
        match step {
            Step::Visit(n) => match tree.kind(n) {
                Literal => values.push(match tree.tokens().kind(tree.token_range(n).start) {
                    String => Some(Part::Alfa),
                    Number => Some(Part::Num),
                    Char => Some(Part::Char),
                    _ => None,
                }),
                NameRef | FieldExpr => values.push(match leaf_type(tree, scope, n) {
                    Ty::Alfa => Some(Part::Alfa),
                    Ty::Num => Some(Part::Num),
                    Ty::Unknown => None,
                }),
                ParenExpr | PrefixExpr => match tree.children(n).next() {
                    Some(inner) => {
                        stack.push(Step::Unary);
                        stack.push(Step::Visit(inner));
                    }
                    None => values.push(None),
                },
                BinaryExpr => {
                    let mut children = tree.children(n);
                    match (children.next(), children.next()) {
                        (Some(l), Some(r)) => {
                            stack.push(Step::Binary(n));
                            stack.push(Step::Visit(r));
                            stack.push(Step::Visit(l));
                        }
                        _ => values.push(None),
                    }
                }
                _ => values.push(None),
            },
            Step::Unary => {
                let inner = values.pop().flatten();
                values.push(inner.and_then(numeric));
            }
            Step::Binary(n) => {
                let right = values.pop().flatten();
                let left = values.pop().flatten();
                let op = operator_token(tree, n).map(|op| tree.tokens().kind(op));
                values.push(match (op, left, right) {
                    (Some(Plus), Some(left), Some(right))
                        if left == Part::Alfa || right == Part::Alfa =>
                    {
                        (left != Part::Num && right != Part::Num).then_some(Part::Alfa)
                    }
                    (Some(Plus | Minus | Star | Slash), Some(left), Some(right)) => {
                        numeric(left).and(numeric(right))
                    }
                    _ => None,
                });
            }
        }
    }
    match values.pop().flatten()? {
        Part::Alfa => Some(VarType::Alfa),
        Part::Num => Some(VarType::Numero),
        Part::Char => None,
    }
}

/// A expressão é uma string ou um nome de tipo alfa, que não vale como índice de tabela.
pub(super) fn is_alfa_leaf(tree: &Tree, scope: &Scope, node: NodeId) -> bool {
    leaf_type(tree, scope, node) == Ty::Alfa
}

/// A expressão é uma soma que o compilador lê como concatenação de alfa.
pub(super) fn is_alfa_concatenation(tree: &Tree, scope: &Scope, node: NodeId) -> bool {
    tree.kind(node) == BinaryExpr
        && operator_token(tree, node).is_some_and(|op| tree.tokens().kind(op) == Plus)
        && assignable(tree, scope, node) == Some(VarType::Alfa)
}

/// Tipo de uma string, número ou nome, sem olhar expressões.
fn leaf_type(tree: &Tree, scope: &Scope, node: NodeId) -> Ty {
    match tree.kind(node) {
        Literal => match tree.tokens().kind(tree.token_range(node).start) {
            String => Ty::Alfa,
            Number => Ty::Num,
            _ => Ty::Unknown,
        },
        NameRef => name_type(tree, scope, node),
        FieldExpr => {
            let ty = match table_field(tree, scope, node) {
                Some((found, _)) => found.field.ty.var_type(),
                None => scope
                    .sql
                    .cursor_field_type(tree, scope.symbols, scope.text, node),
            };
            match ty {
                Some(VarType::Alfa) => Ty::Alfa,
                Some(_) => Ty::Num,
                None => Ty::Unknown,
            }
        }
        _ => Ty::Unknown,
    }
}

/// Campo de tabela do dicionário em `TABELA.Campo`, com o trecho do nome da tabela. A base não
/// pode ser uma variável, como cursor, lista ou tabela definidos na regra, porque aí o campo vem
/// do SQL ou da definição dela.
pub(super) fn table_field<'a>(
    tree: &Tree,
    scope: &Scope<'a>,
    node: NodeId,
) -> Option<(crate::dictionary::Found<'a>, TextRange)> {
    let inherited: &'a Inherited = scope.inherited;
    if inherited.dictionaries.is_empty() {
        return None;
    }
    let (base, field) = table_and_field(tree, scope, node)?;
    let range = tree.text_range(base);
    let found = inherited
        .dictionaries
        .field(&scope.text[range], &scope.text[tree.text_range(field)])?;
    Some((found, range))
}

/// A base e o campo de `NOME.Campo` quando `NOME` é um nome simples que a regra não define nem
/// herda, que só pode ser tabela do dicionário (exposta pelo identificador na regra comum).
pub(super) fn table_and_field(
    tree: &Tree,
    scope: &Scope,
    node: NodeId,
) -> Option<(NodeId, NodeId)> {
    let mut children = tree.children(node);
    let (base, field) = (children.next()?, children.next()?);
    if tree.kind(base) != NameRef || tree.kind(field) != NameRef {
        return None;
    }
    let range = tree.text_range(base);
    if scope.symbols.reference_at(range).is_some() {
        return None;
    }
    if scope.inherited.variable(&scope.text[range]).is_some() {
        return None;
    }
    Some((base, field))
}

/// Tipo de um nome, quando todas as definições que ele alcança concordam.
fn name_type(tree: &Tree, scope: &Scope, node: NodeId) -> Ty {
    let range = tree.text_range(node);
    let Some(reference) = scope.symbols.reference_at(range) else {
        // `ValStr` e `ValRet` são palavras reservadas, alfa e número para o compilador.
        match tree.tokens().kind(tree.token_range(node).start) {
            ValStrKw => return Ty::Alfa,
            ValRetKw => return Ty::Num,
            _ => {}
        }
        return match scope.inherited.variable(&scope.text[range]).map(|v| v.kind) {
            Some(DefKind::Variable(Some(VarType::Alfa))) => Ty::Alfa,
            Some(DefKind::Variable(Some(_))) => Ty::Num,
            Some(_) => Ty::Unknown,
            None => {
                let name = &scope.text[range];
                let identifiers = &scope.inherited.identifiers;
                // A variável que o identificador passa ora alfa, ora número, fica sem tipo.
                let ty = match identifiers.variable(name) {
                    Some(variable) => match variable.ty {
                        Some(ty) => Some(ty),
                        None => return Ty::Unknown,
                    },
                    None => builtins::system_variable(name, scope.context),
                };
                match ty {
                    Some(VarType::Alfa) => Ty::Alfa,
                    Some(_) => Ty::Num,
                    // Na regra de identificador o ERP acrescenta variáveis próprias de cada
                    // identificador. Sem a diretiva que diz quais, ou com um identificador fora do
                    // catálogo, o servidor não as conhece.
                    None if scope.context == Context::Rule && !identifiers.complete => Ty::Unknown,
                    None => Ty::Num,
                }
            }
        };
    };
    let mut ty = Ty::Unknown;
    for &t in &reference.targets {
        let this = match scope.symbols.definitions[t].kind {
            DefKind::Variable(Some(VarType::Alfa)) => Ty::Alfa,
            DefKind::Variable(Some(_)) | DefKind::Parameter(Some(_)) => Ty::Num,
            _ => return Ty::Unknown,
        };
        if ty != Ty::Unknown && ty != this {
            return Ty::Unknown;
        }
        ty = this;
    }
    ty
}

fn is_string(tree: &Tree, node: NodeId) -> bool {
    tree.kind(node) == Literal && tree.tokens().kind(tree.token_range(node).start) == String
}

fn is_relational(tree: &Tree, node: NodeId) -> bool {
    operator_token(tree, node).is_some_and(|op| {
        matches!(
            tree.tokens().kind(op),
            Eq | Lt | Gt | LtEq | GtEq | Neq | RelRun
        )
    })
}

#[cfg(test)]
mod tests {
    use crate::validate::CheckKind::{self, *};
    use crate::validate::SqlMode;

    /// Sem o aviso de definição sem uso, porque os exemplos definem mais do que usam.
    fn checks(text: &str) -> Vec<(CheckKind, &str)> {
        super::super::tests::checks(text)
            .into_iter()
            .filter(|(kind, _)| *kind != CheckKind::Unused)
            .collect()
    }

    const DEFS: &str = "definir alfa aTxt; definir alfa aB; definir numero n; definir data d;\n";

    fn com_defs(text: &str) -> std::string::String {
        format!("{DEFS}{text}")
    }

    /// Dicionário com `E070EMP.CodEmp` número e `E070EMP.NomEmp` alfa, e `E070EMP.USU_Nova` só
    /// no de teste.
    fn dicionarios() -> crate::dictionary::Dictionaries {
        use crate::tbs::{Dictionary, Field, FieldKind, FieldType, Table};
        let field = |name: &str, kind| Field {
            name: name.to_owned(),
            ty: FieldType {
                kind,
                size: 4,
                decimals: 0,
                enumeration: None,
                base: None,
            },
            ..Field::default()
        };
        let table = |fields| Table {
            name: "E070EMP".to_owned(),
            description: std::string::String::new(),
            fields,
            ..Table::default()
        };
        let prod = vec![
            field("CodEmp", FieldKind::Number),
            field("NomEmp", FieldKind::Text),
        ];
        let mut test = prod.clone();
        test.push(field("USU_Nova", FieldKind::Text));
        crate::dictionary::Dictionaries {
            production: Some(std::sync::Arc::new(Dictionary {
                tables: vec![table(prod)],
                ..Dictionary::default()
            })),
            test: Some(std::sync::Arc::new(Dictionary {
                tables: vec![table(test)],
                ..Dictionary::default()
            })),
        }
    }

    /// O [`dicionarios`] com a `E070FIL`, que tem `CodEmp` e `CodFil`.
    fn dicionarios_com_filial() -> crate::dictionary::Dictionaries {
        use crate::tbs::{Field, FieldKind, FieldType, Table};
        let field = |name: &str| Field {
            name: name.to_owned(),
            ty: FieldType {
                kind: FieldKind::Number,
                size: 4,
                decimals: 0,
                enumeration: None,
                base: None,
            },
            ..Field::default()
        };
        let filial = Table {
            name: "E070FIL".to_owned(),
            fields: vec![field("CodEmp"), field("CodFil")],
            ..Table::default()
        };
        let mut dicionarios = dicionarios();
        for dicionario in [&mut dicionarios.production, &mut dicionarios.test] {
            let mut tabelas = dicionario.as_deref().unwrap().clone();
            tabelas.tables.push(filial.clone());
            *dicionario = Some(std::sync::Arc::new(tabelas));
        }
        dicionarios
    }

    fn checks_com_dicionario(text: &str) -> Vec<(CheckKind, &str)> {
        let tree = crate::parse(text).unwrap();
        let symbols = crate::symbols::Symbols::build(&tree, text);
        let mut inherited = crate::form::Inherited::default();
        inherited.dictionaries = dicionarios();
        crate::validate::validate(
            &tree,
            &symbols,
            text,
            crate::builtins::Context::Report,
            &inherited,
        )
        .into_iter()
        .map(|c| (c.kind, &text[c.range]))
        .collect()
    }

    #[test]
    fn tipo_das_colunas_do_cursor_pelo_dicionario() {
        // O tipo da coluna vem do dicionário, pela tabela escrita na frente ou pela única tabela
        // que tem o campo, e a atribuição de outro tipo é cobrada. No SELECT do cursor o
        // compilador não aceita apelido de tabela.
        let base = "definir cursor c; definir numero n; definir alfa a;\n";
        let casos: [(&str, &[(CheckKind, &str)]); 6] = [
            (
                "SELECT E.NomEmp FROM E070EMP E",
                &[
                    (CursorUnknownTable, "E"),
                    (CursorFieldNotInSelect, "CodEmp"),
                    (CursorFieldNotInSelect, "NomFil"),
                ],
            ),
            (
                "SELECT NomEmp FROM E070EMP",
                &[
                    (NumberAndAlfa, "c.NomEmp"),
                    (CursorFieldNotInSelect, "CodEmp"),
                    (CursorFieldNotInSelect, "NomFil"),
                ],
            ),
            (
                "SELECT E.* FROM E070EMP E",
                &[
                    (CursorUnknownTable, "E"),
                    (CursorFieldNotInSelect, "NomEmp"),
                    (CursorFieldNotInSelect, "CodEmp"),
                    (CursorFieldNotInSelect, "NomFil"),
                ],
            ),
            (
                "SELECT e070emp.NomEmp FROM E070EMP",
                &[
                    (NumberAndAlfa, "c.NomEmp"),
                    (CursorFieldNotInSelect, "CodEmp"),
                    (CursorFieldNotInSelect, "NomFil"),
                ],
            ),
            (
                "SELECT F.NomFil, E.NomEmp FROM E070EMP E, E070FIL F",
                &[
                    (CursorUnknownTable, "F"),
                    (CursorUnknownTable, "E"),
                    (CursorFieldNotInSelect, "CodEmp"),
                ],
            ),
            (
                "SELECT CodEmp FROM E070EMP E, E070FIL F",
                &[
                    (CursorFieldNotInSelect, "NomEmp"),
                    (AlfaAndNumber, "c.CodEmp"),
                    (CursorFieldNotInSelect, "NomFil"),
                ],
            ),
        ];
        for (sql, esperados) in casos {
            let text = format!(
                "{base}c.SQL \"{sql}\";\nc.AbrirCursor();\nn = c.NomEmp;\na = c.CodEmp;\nn = c.NomFil;\n"
            );
            assert_eq!(checks_com_dicionario(&text), esperados, "{sql}");
        }
    }

    #[test]
    fn posicao_dos_avisos_dentro_do_sql() {
        // O trecho de cada aviso é o nome no literal da regra, também depois de continuação de
        // linha, aspas escapadas, acento, INTO, ORDER BY e JOIN, no SQL nativo e no Senior SQL 2.
        type Caso<'a> = (Option<bool>, &'a str, &'a [(CheckKind, &'a str)]);
        let casos: [Caso; 12] = [
            (
                Some(false),
                "SELECT CodEmp, \\\n       Xpto FROM E070EMP",
                &[(CursorUnknownField, "Xpto"), (CursorColumnUnused, "Xpto")],
            ),
            (
                Some(false),
                "SELECT CodEmp FROM E070EMP WHERE NomEmp = \\\"A\\\" AND Xyz = 1",
                &[],
            ),
            (
                Some(false),
                "SELECT CodEmp FROM E070EMP WHERE NomEmp = 'Ação' AND Xyz = 1",
                &[],
            ),
            (
                Some(false),
                "SELECT CodEmp INTO :n FROM E070EMP WHERE Xyz = 1",
                &[],
            ),
            (Some(false), "SELECT CodEmp FROM E070EMP ORDER BY Xyz", &[]),
            (
                Some(false),
                "SELECT E.CodEmp FROM E070EMP E JOIN E070FIL F ON F.Xyz = E.CodEmp",
                &[(CursorUnknownTable, "E"), (NativeUnknownTable, "E070FIL")],
            ),
            (
                Some(true),
                "SELECT CodEmp, \\\n       Xpto FROM E070EMP",
                &[(CursorUnknownField, "Xpto"), (CursorColumnUnused, "Xpto")],
            ),
            (
                Some(true),
                "SELECT CodEmp FROM E070EMP WHERE NomEmp = \\\"A\\\" AND Xyz = 1",
                &[(Sql2UnknownSymbol, "Xyz")],
            ),
            (
                Some(true),
                "SELECT CodEmp FROM E070EMP WHERE NomEmp = 'Ação' AND Xyz = 1",
                &[(Sql2UnknownSymbol, "Xyz")],
            ),
            (
                Some(true),
                "SELECT CodEmp INTO :n FROM E070EMP WHERE Xyz = 1",
                &[(Sql2UnknownSymbol, "Xyz")],
            ),
            (
                Some(true),
                "SELECT CodEmp FROM E070EMP ORDER BY Xyz",
                &[(Sql2OrderBy, "Xyz")],
            ),
            (
                Some(true),
                "SELECT E.CodEmp FROM E070EMP E JOIN E070FIL F ON F.Xyz = E.CodEmp",
                &[(CursorUnknownTable, "E"), (Sql2Join, "JOIN")],
            ),
        ];
        let base = "definir cursor c; definir numero n; definir alfa a;\n";
        for (modo, sql, esperados) in casos {
            let text = format!("{base}c.SQL \"{sql}\";\nc.AbrirCursor();\n");
            let tree = crate::parse(&text).unwrap();
            let symbols = crate::symbols::Symbols::build(&tree, &text);
            let mut inherited = crate::form::Inherited::default();
            inherited.dictionaries = dicionarios();
            inherited.senior_sql2 = modo;
            let found: Vec<(CheckKind, &str)> = crate::validate::validate(
                &tree,
                &symbols,
                &text,
                crate::builtins::Context::Rule,
                &inherited,
            )
            .into_iter()
            .filter(|c| c.kind != Unused)
            .map(|c| (c.kind, &text[c.range]))
            .collect();
            assert_eq!(found, esperados, "{modo:?} {sql}");
        }
    }

    #[test]
    fn tabela_desconhecida_sai_uma_vez_por_lugar() {
        // A tabela que as colunas do cursor já acusaram não sai de novo pelo SQL nativo nem pelo
        // Senior SQL 2. A de uma subconsulta sai, e no ExecSql sai sempre.
        let rodar = |modo: Option<bool>, text: &str| -> Vec<(CheckKind, std::string::String)> {
            let tree = crate::parse(text).unwrap();
            let symbols = crate::symbols::Symbols::build(&tree, text);
            let mut inherited = crate::form::Inherited::default();
            inherited.dictionaries = dicionarios();
            inherited.senior_sql2 = modo;
            crate::validate::validate(
                &tree,
                &symbols,
                text,
                crate::builtins::Context::Rule,
                &inherited,
            )
            .into_iter()
            .filter(|c| c.kind != Unused)
            .map(|c| (c.kind, text[c.range].to_owned()))
            .collect()
        };
        let base = "definir cursor c; definir numero n; definir alfa a;\n";
        let cursor = |sql: &str| format!("{base}c.SQL \"{sql}\";\nc.AbrirCursor();\n");
        let e = || "E999XYZ".to_owned();
        let casos = [
            (
                Some(false),
                cursor("SELECT Xpto FROM E999XYZ"),
                vec![(CursorUnknownFromTable, e())],
            ),
            (
                Some(false),
                cursor("SELECT CodEmp FROM E070EMP WHERE CodEmp IN (SELECT CodEmp FROM E999XYZ)"),
                vec![(NativeUnknownTable, e())],
            ),
            (
                Some(false),
                cursor("SELECT Xpto FROM E999XYZ WHERE Xpto IN (SELECT A FROM E999XYZ)"),
                vec![(CursorUnknownFromTable, e())],
            ),
            (
                Some(false),
                format!("{base}ExecSql \"UPDATE E999XYZ SET A = 1\";\n"),
                vec![(NativeUnknownTable, e())],
            ),
            (
                Some(true),
                cursor("SELECT Xpto FROM E999XYZ"),
                vec![(CursorUnknownFromTable, e())],
            ),
            (
                Some(true),
                cursor("SELECT CodEmp FROM E070EMP WHERE CodEmp IN (SELECT CodEmp FROM E999XYZ)"),
                vec![(Sql2UnknownTable, e())],
            ),
            (
                Some(true),
                cursor("SELECT Xpto FROM E999XYZ WHERE Xpto IN (SELECT A FROM E999XYZ)"),
                vec![(CursorUnknownFromTable, e()), (Sql2UnknownTable, e())],
            ),
            (
                Some(true),
                format!("{base}ExecSql \"UPDATE E999XYZ SET A = 1\";\n"),
                vec![(Sql2UnknownTable, e())],
            ),
        ];
        for (modo, text, esperados) in casos {
            assert_eq!(rodar(modo, &text), esperados, "{modo:?} {text}");
        }
    }

    #[test]
    fn tipos_nas_chamadas_e_atribuicoes() {
        use crate::builtins::Context;
        // Cada aviso com o trecho e o nome citado na mensagem.
        let rodar = |context: Context, text: &str, others: &[&str]| {
            let tree = crate::parse(text).unwrap();
            let inherited = crate::form::Inherited::from_rules(
                others
                    .iter()
                    .enumerate()
                    .map(|(i, o)| (format!("r{i}/rule.txt").into(), (*o).to_owned())),
            );
            let symbols = crate::symbols::Symbols::build(&tree, text);
            crate::validate::validate(&tree, &symbols, text, context, &inherited)
                .into_iter()
                .filter(|c| !matches!(c.kind, Unused | UnusedParameter | UnusedFunction))
                .map(|c| {
                    let name = c.name.map(|n| text[tree.text_range(n)].to_owned());
                    (c.kind, text[c.range].to_owned(), name)
                })
                .collect::<Vec<_>>()
        };
        let s = |t: &str| t.to_owned();
        let d = "Definir Funcao g(Numero a);";
        // No relatório, a função definida em mais de uma regra não tem a chamada conferida.
        assert_eq!(
            rodar(Context::Report, "g(1, 2);", &[d]),
            [(TooManyArguments, s("g"), None)]
        );
        assert_eq!(rodar(Context::Report, "g(1, 2);", &[d, d]), []);
        // Vale a assinatura da declaração, não a da implementação.
        assert_eq!(
            rodar(
                Context::Rule,
                "Definir Funcao f(Numero pA);\nf(\"x\");\nFuncao f(Alfa pA); { }",
                &[]
            ),
            [(AlfaArgument, s("\"x\""), Some(s("pA")))]
        );
        assert_eq!(
            rodar(
                Context::Rule,
                "Definir Funcao f(Alfa pNome);\nf(1);\nFuncao f(Alfa pNome); { }",
                &[]
            ),
            [(NumberArgument, s("1"), Some(s("pNome")))]
        );
        for (context, text, expected) in [
            (
                Context::Rule,
                "definir alfa a;\nIntParaAlfa(1);",
                vec![(TooFewArguments, s("IntParaAlfa"))],
            ),
            (
                Context::Rule,
                "definir alfa a;\nIntParaAlfa(1, a, 2);",
                vec![(TooManyArguments, s("IntParaAlfa"))],
            ),
            (
                Context::Rule,
                "definir numero n;\nTamanhoAlfa(1, n);",
                vec![(NumberArgument, s("1"))],
            ),
            (Context::Rule, "definir alfa a;\na = 'X' + \"y\";", vec![]),
            (
                Context::Rule,
                "definir numero n;\nn = 'X' + \"y\";",
                vec![(NumberAndAlfa, s("\"y\""))],
            ),
            (
                Context::Rule,
                "definir numero n;\nn = ValStr;",
                vec![(NumberAndAlfa, s("ValStr"))],
            ),
            (
                Context::Rule,
                "definir alfa a;\na = ValRet;",
                vec![(AlfaAndNumber, s("ValRet"))],
            ),
            // Na regra de identificador o ERP acrescenta variáveis que o servidor não conhece.
            (Context::Rule, "definir alfa a;\na = xyz;", vec![]),
            (
                Context::Report,
                "definir alfa a;\na = xyz;",
                vec![(AlfaAndNumber, s("xyz"))],
            ),
        ] {
            let found: Vec<_> = rodar(context, text, &[])
                .into_iter()
                .map(|(k, t, _)| (k, t))
                .collect();
            assert_eq!(found, expected, "{text}");
        }
    }

    #[test]
    fn coluna_retornada_com_tabela_e_apelido_no_select() {
        // O `T.*` vira os campos da tabela do apelido, e o `SQL_Retornar*` de outra coluna é
        // cobrado.
        let regra = |sql: &str| {
            format!(
                "definir alfa aQ; definir alfa a;\nSQL_Criar(aQ);\nSQL_DefinirComando(aQ, \"{sql}\");\n\
                 SQL_RetornarAlfa(aQ, \"NomEmp\", a);\nSQL_RetornarAlfa(aQ, \"NomFil\", a);"
            )
        };
        let fora = |text: &str| -> Vec<std::string::String> {
            checks_com_dicionario(text)
                .into_iter()
                .filter(|(k, _)| *k == ReturnedColumnNotInSelect)
                .map(|(_, t)| t.to_owned())
                .collect()
        };
        assert_eq!(fora(&regra("SELECT E.* FROM E070EMP E")), ["\"NomFil\""]);
        assert_eq!(
            fora(&regra("SELECT F.* FROM E999XYZ E, E070EMP F")),
            ["\"NomFil\""]
        );
        assert_eq!(
            fora(&regra("SELECT e070emp.* FROM E070EMP")),
            ["\"NomFil\""]
        );
        assert!(fora(&regra("SELECT X.* FROM E070EMP E")).is_empty());
    }

    #[test]
    fn sql_nativo_do_sql_definircomando_contra_o_dicionario() {
        let regra = |nativo: &str| {
            format!(
                "definir alfa aQ;\nSQL_Criar(aQ);\nSQL_UsarAbrangencia(aQ, 0);\n{nativo}\
                 SQL_DefinirComando(aQ, \"SELECT E.NomEmpp FROM E070EMP E, E999XXX\");"
            )
        };
        let nativo = regra("SQL_UsarSQLSenior2(aQ, 0);\n");
        assert_eq!(
            checks_com_dicionario(&nativo),
            [
                (NativeUnknownField, "E.NomEmpp"),
                (NativeUnknownTable, "E999XXX")
            ]
        );
        // Sem o SQL nativo o objeto fica no Senior SQL 2, que tem as conferências dele.
        use crate::validate::Sql2Error::{UnknownField, UnknownTable};
        assert_eq!(
            checks_com_dicionario(&regra("")),
            [
                (CommandSql2(UnknownField), "E.NomEmpp"),
                (CommandSql2(UnknownTable), "E999XXX")
            ]
        );
    }

    #[test]
    fn senior_sql_2_no_sql_definircomando() {
        use crate::validate::Sql2Error::*;
        let checks = |text: &str, sql2: Option<bool>| -> Vec<(CheckKind, std::string::String)> {
            let tree = crate::parse(text).unwrap();
            let symbols = crate::symbols::Symbols::build(&tree, text);
            let mut inherited = crate::form::Inherited::default();
            inherited.dictionaries = dicionarios();
            inherited.senior_sql2 = sql2;
            crate::validate::validate(
                &tree,
                &symbols,
                text,
                crate::builtins::Context::Rule,
                &inherited,
            )
            .into_iter()
            .filter(|c| c.kind != Unused)
            .map(|c| (c.kind, text[c.range].to_owned()))
            .collect()
        };
        let regra = |sql: &str| {
            format!("definir alfa aQ;\nSQL_Criar(aQ);\nSQL_DefinirComando(aQ, \"{sql}\");")
        };
        let um = |error, text: &str| vec![(CommandSql2(error), text.to_owned())];
        // Os casos que rodaram no ERP, com a mesma mensagem que o Senior SQL 2 dá no cursor.
        for (sql, esperado) in [
            (
                "SELECT NAOEXISTE FROM E070EMP",
                um(UnknownSymbol, "NAOEXISTE"),
            ),
            (
                "SELECT CodEmp FROM E070EMP WHERE NAOEXISTE = 1",
                um(UnknownSymbol, "NAOEXISTE"),
            ),
            (
                "SELECT CodEmp FROM NAOEXISTE",
                um(UnknownTable, "NAOEXISTE"),
            ),
            (
                "SELECT E070EMP.CodEmp FROM E070EMP INNER JOIN E070FIL ON E070FIL.CodEmp = 1",
                um(Join, "INNER"),
            ),
            (
                "SELECT CodEmp FROM E070EMP ORDER BY NomEmp",
                um(OrderBy, "NomEmp"),
            ),
            (
                "SELECT E070EMP.NAOEXISTE FROM E070EMP",
                um(UnknownField, "E070EMP.NAOEXISTE"),
            ),
            (
                "SELECT CodEmp FROM E070EMP GROUP BY NAOEXISTE",
                um(UnknownField, "NAOEXISTE"),
            ),
            ("SELECT E.CodEmp, NomEmp FROM E070EMP E", Vec::new()),
        ] {
            // O objeto usa o Senior SQL 2 mesmo na regra que não usa a opção.
            for sql2 in [Some(true), Some(false), None] {
                assert_eq!(checks(&regra(sql), sql2), esperado, "{sql} {sql2:?}");
            }
        }
        // O objeto criado em outra regra pode estar no SQL nativo, e não é conferido.
        let sem_criar =
            "definir alfa aQ;\nSQL_DefinirComando(aQ, \"SELECT NAOEXISTE FROM E070EMP\");";
        assert!(checks(sem_criar, Some(true)).is_empty());
        // Só o SELECT foi testado.
        assert!(checks(&regra("UPDATE E070EMP SET NAOEXISTE = 1"), Some(true)).is_empty());
        // O objeto com o SQL nativo fica com a conferência do SQL nativo.
        let nativo = "definir alfa aQ;\nSQL_Criar(aQ);\nSQL_UsarSQLSenior2(aQ, 0);\n\
                      SQL_UsarAbrangencia(aQ, 0);\nSQL_DefinirComando(aQ, \"SELECT NAOEXISTE FROM E999XXX\");";
        assert_eq!(
            checks(nativo, Some(true)),
            [(NativeUnknownTable, "E999XXX".to_owned())]
        );
    }

    #[test]
    fn sql_nativo_do_cursor_e_do_execsql_na_regra_sem_senior_sql_2() {
        let checks = |text: &str, sql2: Option<bool>| -> Vec<(CheckKind, std::string::String)> {
            let tree = crate::parse(text).unwrap();
            let symbols = crate::symbols::Symbols::build(&tree, text);
            let mut inherited = crate::form::Inherited::default();
            inherited.dictionaries = dicionarios();
            inherited.senior_sql2 = sql2;
            crate::validate::validate(
                &tree,
                &symbols,
                text,
                crate::builtins::Context::Rule,
                &inherited,
            )
            .into_iter()
            .filter(|c| !matches!(c.kind, Unused | CursorColumnUnused))
            .map(|c| (c.kind, text[c.range].to_owned()))
            .collect()
        };
        let par = |kind, text: &str| (kind, text.to_owned());
        let regra = "definir cursor c;\n\
                     c.SQL \"SELECT CodEmp FROM E070EMP WHERE E070EMP.Naoexiste = 1\";\n\
                     ExecSql \"UPDATE E999XXX SET A = 1 WHERE EXISTS (SELECT 1 FROM E999XXX)\";\n\
                     ExecSqlEx(\"DELETE FROM E070EMP E WHERE E.NomEmpp = 'x'\", n, a);";
        let regra = format!("definir numero n; definir alfa a;\n{regra}");
        assert_eq!(
            checks(&regra, Some(false)),
            [
                par(NativeUnknownField, "E070EMP.Naoexiste"),
                // A mesma tabela sai uma vez por comando.
                par(NativeUnknownTable, "E999XXX"),
                par(NativeUnknownField, "E.NomEmpp"),
            ]
        );
        // Com o Senior SQL 2 valem as conferências dele, e sem a opção o modo não é conhecido.
        assert!(
            !checks(&regra, Some(true))
                .iter()
                .any(|(k, _)| matches!(k, NativeUnknownTable | NativeUnknownField))
        );
        assert!(checks(&regra, None).is_empty());

        // A tabela que a leitura das colunas do cursor já acusou não sai de novo no FROM.
        let cursor = "definir cursor c;\nc.SQL \"SELECT E999XXX.A FROM E999XXX\";";
        assert_eq!(
            checks(cursor, Some(false)),
            [par(CursorUnknownFromTable, "E999XXX")]
        );
    }

    #[test]
    fn campo_de_cursor_pelo_sql_e_pelo_dicionario() {
        let cursor = |sql: &str, uso: &str| {
            format!(
                "definir alfa aTxt; definir numero n; definir cursor c;\nc.SQL \"{sql}\";\n{uso}"
            )
        };
        // Com e sem a tabela na frente e pelo *, o tipo vem do dicionário.
        for sql in [
            "SELECT E070EMP.CodEmp, E070EMP.NomEmp FROM E070EMP",
            "SELECT CodEmp, NomEmp FROM E070EMP",
            "SELECT * FROM E070EMP",
        ] {
            let ok = cursor(sql, "aTxt = c.NomEmp; n = c.CodEmp;");
            assert!(checks_com_dicionario(&ok).is_empty(), "{sql}");
            let erro = cursor(sql, "aTxt = c.CodEmp; n = c.NomEmp;");
            assert_eq!(
                checks_com_dicionario(&erro),
                [(AlfaAndNumber, "c.CodEmp"), (NumberAndAlfa, "c.NomEmp")],
                "{sql}"
            );
        }
        // A coluna sem tabela é da primeira tabela do FROM, e o * também.
        let duas = cursor(
            "SELECT CodEmp, T.NomEmp FROM E070EMP, T",
            "aTxt = c.CodEmp;",
        );
        assert_eq!(
            checks_com_dicionario(&duas),
            [(CursorUnknownFromTable, "T"), (AlfaAndNumber, "c.CodEmp")]
        );
        // O * junto com o mesmo campo de outra tabela repete o nome.
        assert_eq!(
            checks_com_dicionario(&cursor(
                "SELECT *, T.CodEmp FROM E070EMP, T",
                "n = c.CodEmp;"
            )),
            [
                (CursorUnknownFromTable, "T"),
                (CursorRepeatedField, "T.CodEmp")
            ]
        );
        // Campo fora do SELECT, mesmo existindo na tabela.
        let fora = cursor("SELECT CodEmp FROM E070EMP", "aTxt = c.NomEmp;");
        assert_eq!(
            checks_com_dicionario(&fora),
            [(CursorFieldNotInSelect, "NomEmp")]
        );
    }

    #[test]
    fn colunas_do_cursor_pelo_dicionario() {
        let cursor = |sql: &str| format!("definir cursor c;\nc.SQL \"{sql}\";");
        let checks = |sql: &str| -> Vec<(CheckKind, std::string::String)> {
            checks_com_dicionario(&cursor(sql))
                .into_iter()
                .map(|(kind, text)| (kind, text.to_owned()))
                .collect()
        };
        let um = |kind, text: &str| vec![(kind, text.to_owned())];
        // O que vem antes do ponto é lido como tabela, e apelido e função não são.
        assert_eq!(
            checks("SELECT E.CodEmp, E.NomEmp FROM E070EMP E"),
            um(CursorUnknownTable, "E")
        );
        assert_eq!(
            checks("SELECT MAX(E070EMP.CodEmp) FROM E070EMP"),
            um(CursorUnknownTable, "MAX(E070EMP")
        );
        // A coluna sem tabela é procurada na primeira tabela do FROM, e o erro fica nela.
        assert_eq!(
            checks("SELECT CodEmp FROM E999XXX, E070EMP WHERE 1 = 1"),
            um(CursorUnknownFromTable, "E999XXX")
        );
        assert_eq!(
            checks("SELECT CodEmp, Nome FROM E070EMP"),
            um(CursorUnknownField, "Nome")
        );
        assert_eq!(
            checks("select e070emp.codemp, e070emp.nome x from e070emp"),
            um(CursorUnknownField, "e070emp.nome")
        );
        assert_eq!(
            checks("SELECT COUNT(*) FROM E070EMP"),
            um(CursorUnknownField, "COUNT(*)")
        );
        assert_eq!(
            checks("SELECT USU_Nova FROM E070EMP"),
            um(OnlyInTest, "USU_Nova")
        );
        // A posição vale com o SQL emendado em várias linhas.
        assert_eq!(
            checks("SELECT CodEmp, \\\n   E070EMP.Nome \\\n FROM E070EMP"),
            um(CursorUnknownField, "E070EMP.Nome")
        );
        // O compilador não confere o *, o WHERE, o ORDER BY nem o que vem depois do espaço.
        for sql in [
            "SELECT * FROM E999XXX",
            "SELECT CodEmp FROM E070EMP WHERE Nada = 1 AND X.Y = 2 ORDER BY Outro",
            "SELECT E070EMP.CodEmp Apelido FROM E070EMP",
            "SELECT CodEmp FROM E070EMP INNER JOIN E999XXX ON 1 = 1",
        ] {
            assert!(checks(sql).is_empty(), "{sql}");
        }
        // Sem dicionário só a tabela fora do FROM é conferida, porque ela não depende dele.
        assert!(super::super::tests::checks(&cursor("SELECT W.Y, Z FROM W")).is_empty());
        assert_eq!(
            super::super::tests::checks(&cursor("SELECT X.Y, Z FROM W")),
            [(CursorTableNotInFrom(SqlMode::Unknown), "X.Y")]
        );
    }

    #[test]
    fn coluna_do_cursor_com_tabela_fora_do_from_ou_ambigua() {
        // Erro com o Senior SQL 2 e aviso no SQL nativo e no modo desconhecido. No ERP, com o
        // Senior SQL 2 o comando não compila, e no SQL nativo compila.
        let regra = |sql: &str| {
            format!(
                "definir cursor c; definir numero n;\nc.SQL \"{sql}\";\nc.AbrirCursor();\n\
                 n = c.CodFil;\nn = c.CodEmp;\nc.FecharCursor();"
            )
        };
        let checks = |text: &str, modo: Option<bool>, dicionario: bool| {
            let tree = crate::parse(text).unwrap();
            let symbols = crate::symbols::Symbols::build(&tree, text);
            let mut inherited = crate::form::Inherited::default();
            if dicionario {
                inherited.dictionaries = dicionarios_com_filial();
            }
            inherited.senior_sql2 = modo;
            let rule = crate::builtins::Context::Rule;
            crate::validate::validate(&tree, &symbols, text, rule, &inherited)
                .into_iter()
                .filter(|c| !matches!(c.kind, CursorFieldNotInSelect | CursorColumnUnused))
                .map(|c| (c.kind, text[c.range].to_owned(), c.label))
                .collect::<Vec<_>>()
        };
        let modos = [
            (Some(true), SqlMode::Sql2),
            (Some(false), SqlMode::Native),
            (None, SqlMode::Unknown),
        ];
        let fora = regra("SELECT E070FIL.CodFil FROM E070EMP WHERE E070EMP.CodEmp = 1");
        let ambigua = regra("SELECT CodEmp FROM E070EMP, E070FIL WHERE E070EMP.CodEmp = 1");
        for (modo, esperado) in modos {
            let label = |l: &str| Some(l.to_owned());
            assert_eq!(
                checks(&fora, modo, true),
                [(
                    CursorTableNotInFrom(esperado),
                    "E070FIL.CodFil".to_owned(),
                    label("E070FIL")
                )],
                "{modo:?}"
            );
            // A tabela fora do FROM não depende do dicionário.
            assert_eq!(
                checks(&fora, modo, false),
                [(
                    CursorTableNotInFrom(esperado),
                    "E070FIL.CodFil".to_owned(),
                    label("E070FIL")
                )],
                "{modo:?}"
            );
            assert_eq!(
                checks(&ambigua, modo, true),
                [(
                    CursorAmbiguousColumn(esperado),
                    "CodEmp".to_owned(),
                    label("E070EMP E070FIL")
                )],
                "{modo:?}"
            );
            // A ambiguidade precisa dos campos de todas as tabelas do FROM.
            assert!(checks(&ambigua, modo, false).is_empty(), "{modo:?}");
            for sql in [
                // A tabela e o apelido do FROM.
                "SELECT E070FIL.CodFil FROM E070EMP, E070FIL WHERE E070EMP.CodEmp = 1",
                "SELECT F.CodFil, E.CodEmp FROM E070EMP E, E070FIL F WHERE E.CodEmp = 1",
                // O campo com a tabela na frente e o que só uma tabela tem.
                "SELECT E070EMP.CodEmp FROM E070EMP, E070FIL WHERE E070EMP.CodEmp = 1",
                // A tabela com apelido escrita pelo nome não foi testada no ERP.
                "SELECT E070EMP.CodEmp FROM E070EMP E WHERE E.CodEmp = 1",
                // O nome do WHERE não é coluna do cursor.
                "SELECT E070EMP.CodEmp FROM E070EMP WHERE E070FIL.CodFil = 1",
            ] {
                let found = checks(&regra(sql), modo, true);
                assert!(
                    !found.iter().any(|(k, ..)| matches!(
                        k,
                        CursorTableNotInFrom(_) | CursorAmbiguousColumn(_)
                    )),
                    "{modo:?} {sql}: {found:?}"
                );
            }
            // A coluna que a leitura das colunas já recusa não sai de novo, como o campo que a
            // tabela não tem e a função, lida como tabela.
            for (sql, kind, trecho) in [
                (
                    "SELECT E070FIL.Xpto FROM E070EMP",
                    CursorUnknownField,
                    "E070FIL.Xpto",
                ),
                (
                    "SELECT MAX(E070FIL.CodFil) FROM E070EMP",
                    CursorUnknownTable,
                    "MAX(E070FIL",
                ),
            ] {
                let found = checks(&regra(sql), modo, true);
                assert_eq!(
                    found
                        .iter()
                        .map(|(k, t, _)| (*k, t.as_str()))
                        .filter(|(k, _)| !matches!(k, Sql2UnknownSymbol))
                        .collect::<Vec<_>>(),
                    [(kind, trecho)],
                    "{modo:?} {sql}"
                );
            }
        }
        // O erro de outra coluna não esconde a tabela fora do FROM.
        for (modo, esperado) in modos {
            let found = checks(
                &regra("SELECT E070EMP.Xpto, E070FIL.CodFil FROM E070EMP"),
                modo,
                true,
            );
            let kinds: Vec<_> = found.iter().map(|(k, t, _)| (*k, t.as_str())).collect();
            assert_eq!(
                kinds,
                [
                    (CursorUnknownField, "E070EMP.Xpto"),
                    (CursorTableNotInFrom(esperado), "E070FIL.CodFil")
                ],
                "{modo:?}"
            );
        }
        // O campo que só o dicionário de teste tem compila na base de teste, e não esconde a
        // tabela fora do FROM.
        for (modo, esperado) in modos {
            let found = checks(&regra("SELECT E070EMP.USU_Nova FROM E070FIL"), modo, true);
            let kinds: Vec<_> = found.iter().map(|(k, t, _)| (*k, t.as_str())).collect();
            assert_eq!(
                kinds,
                [
                    (OnlyInTest, "E070EMP.USU_Nova"),
                    (CursorTableNotInFrom(esperado), "E070EMP.USU_Nova")
                ],
                "{modo:?}"
            );
        }
        // Com apelido no FROM, o rótulo leva o apelido de cada tabela depois de `/`.
        let apelidos = regra("SELECT CodEmp FROM E070EMP E, E070FIL WHERE E.CodEmp = 1");
        assert_eq!(
            checks(&apelidos, Some(true), true),
            [(
                CursorAmbiguousColumn(SqlMode::Sql2),
                "CodEmp".to_owned(),
                Some("E070EMP/E E070FIL".to_owned())
            )]
        );
        // A coluna sem tabela que só a segunda tabela tem continua com o SEN075 nos dois modos.
        let segunda = regra("SELECT CodFil FROM E070EMP, E070FIL WHERE E070EMP.CodEmp = 1");
        for (modo, _) in modos {
            assert_eq!(
                checks(&segunda, modo, true),
                [(
                    CursorUnknownField,
                    "CodFil".to_owned(),
                    Some("E070EMP.CODFIL".to_owned())
                )],
                "{modo:?}"
            );
        }
        // O `ExecSql` continua com o texto do Senior SQL 2 e sem conferência no modo nativo.
        let exec = "ExecSql \"SELECT E070FIL.CodFil FROM E070EMP WHERE E070EMP.CodEmp = 1\";";
        assert_eq!(
            checks(exec, Some(true), true),
            [(
                Sql2UnknownSymbol,
                "E070FIL.CodFil".to_owned(),
                Some("E070FIL.CODFIL".to_owned())
            )]
        );
        assert!(checks(exec, Some(false), true).is_empty());
    }

    #[test]
    fn campo_fora_do_cursor_com_asterisco_leva_a_tabela() {
        // O rótulo do SEN055 leva o cursor e, depois de `|`, as tabelas cujos campos o `*` traz.
        let rotulos = |sql: &str| {
            let text = format!(
                "definir cursor c; definir numero n;\nc.SQL \"{sql}\";\nc.AbrirCursor();\n\
                 n = c.Xpto;\nc.FecharCursor();"
            );
            let tree = crate::parse(&text).unwrap();
            let symbols = crate::symbols::Symbols::build(&tree, &text);
            let mut inherited = crate::form::Inherited::default();
            inherited.dictionaries = dicionarios_com_filial();
            let rule = crate::builtins::Context::Rule;
            crate::validate::validate(&tree, &symbols, &text, rule, &inherited)
                .into_iter()
                .filter(|c| c.kind == CursorFieldNotInSelect)
                .map(|c| c.label.unwrap())
                .collect::<Vec<_>>()
        };
        assert_eq!(rotulos("SELECT CodEmp FROM E070EMP"), ["C"]);
        assert_eq!(rotulos("SELECT * FROM E070EMP"), ["C|E070EMP"]);
        assert_eq!(
            rotulos("SELECT *, E070FIL.CodFil FROM E070EMP, E070FIL"),
            ["C|E070EMP"]
        );
        // A mesma tabela de dois SQL do cursor aparece uma vez.
        assert_eq!(
            rotulos("SELECT * FROM E070EMP\";\nc.SQL \"SELECT * FROM E070EMP WHERE CodEmp = 1"),
            ["C|E070EMP"]
        );
        // A tabela do `*` que o dicionário não tem deixa o cursor sem conferência.
        assert!(rotulos("SELECT * FROM E999XXX").is_empty());
    }

    #[test]
    fn tabela_do_from_fora_do_dicionario_e_apelido() {
        let cursor = |sql: &str| format!("definir cursor c;\nc.SQL \"{sql}\";");
        let checks = |sql: &str| -> Vec<(CheckKind, std::string::String)> {
            checks_com_dicionario(&cursor(sql))
                .into_iter()
                .map(|(kind, text)| (kind, text.to_owned()))
                .collect()
        };
        // A tabela do FROM que o dicionário não tem, com ou sem a tabela na coluna.
        assert_eq!(
            checks("SELECT E999XXX.A FROM E999XXX"),
            [(CursorUnknownFromTable, "E999XXX".to_owned())]
        );
        assert_eq!(
            checks("SELECT A FROM E999XXX E"),
            [(CursorUnknownFromTable, "E999XXX".to_owned())]
        );
        assert_eq!(
            checks("SELECT E070EMP.CodEmp, E999XXX.A FROM E070EMP, E999XXX WHERE 1 = 1"),
            [(CursorUnknownFromTable, "E999XXX".to_owned())]
        );
        // O apelido e a função continuam com a explicação deles.
        assert_eq!(
            checks("SELECT E.CodEmp FROM E070EMP E"),
            [(CursorUnknownTable, "E".to_owned())]
        );
        assert_eq!(
            checks("SELECT MAX(E070EMP.CodEmp) FROM E070EMP"),
            [(CursorUnknownTable, "MAX(E070EMP".to_owned())]
        );
    }

    #[test]
    fn colunas_do_cursor_que_a_regra_nao_le() {
        let regra = |sql: &str, uso: &str| {
            format!(
                "definir cursor c; definir numero n; definir alfa a;\nc.SQL \"{sql}\";\n\
                 c.AbrirCursor();\n{uso}\nc.FecharCursor();"
            )
        };
        let sem_uso = |text: &str, context| -> Vec<(CheckKind, std::string::String)> {
            let tree = crate::parse(text).unwrap();
            let symbols = crate::symbols::Symbols::build(&tree, text);
            let mut inherited = crate::form::Inherited::default();
            inherited.dictionaries = dicionarios();
            crate::validate::validate(&tree, &symbols, text, context, &inherited)
                .into_iter()
                .filter(|c| matches!(c.kind, CursorColumnUnused | CursorStarUnused))
                .map(|c| (c.kind, text[c.range].to_owned()))
                .collect()
        };
        let rule = crate::builtins::Context::Rule;
        let checks = |sql: &str, uso: &str| sem_uso(&regra(sql, uso), rule);
        let um = |kind, text: &str| vec![(kind, text.to_owned())];

        let duas = "SELECT CodEmp, E070EMP.NomEmp FROM E070EMP";
        assert_eq!(
            checks(duas, "n = c.CodEmp;"),
            um(CursorColumnUnused, "E070EMP.NomEmp")
        );
        assert!(checks(duas, "n = c.codemp; a = c.NOMEMP;").is_empty());
        // O nome do campo num texto não é leitura.
        assert_eq!(
            checks(duas, "n = c.CodEmp; a = \"usa c.NomEmp\";"),
            um(CursorColumnUnused, "E070EMP.NomEmp")
        );
        // O campo do ORDER BY fica, porque com o Senior SQL 2 ele tem que estar no SELECT.
        for ordem in ["NomEmp", "E070EMP.NOMEMP DESC, CodEmp"] {
            let sql = format!("{duas} ORDER BY {ordem}");
            assert!(checks(&sql, "n = c.CodEmp;").is_empty(), "{sql}");
        }
        assert_eq!(
            checks(&format!("{duas} ORDER BY NomEmpresa"), "n = c.CodEmp;"),
            um(CursorColumnUnused, "E070EMP.NomEmp")
        );
        // Sem nenhuma leitura, a primeira coluna fica, porque o SELECT precisa de uma.
        let so_achou = "se (c.Achou) { n = 1; }";
        assert!(checks("SELECT CodEmp FROM E070EMP", so_achou).is_empty());
        assert_eq!(
            checks(duas, so_achou),
            um(CursorColumnUnused, "E070EMP.NomEmp")
        );
        // O * conta os campos da tabela no dicionário.
        let tudo = "SELECT * FROM E070EMP";
        assert_eq!(checks(tudo, "n = c.CodEmp;"), um(CursorStarUnused, "*"));
        assert_eq!(checks(tudo, so_achou), um(CursorStarUnused, "*"));
        assert!(checks(tudo, "n = c.CodEmp; a = c.NomEmp;").is_empty());
        assert!(checks("SELECT * FROM E999XXX", "n = c.CodEmp;").is_empty());
        // A coluna com apelido não vira campo do cursor e fica de fora.
        assert!(
            checks(
                "SELECT CodEmp, E070EMP.NomEmp Nome FROM E070EMP",
                "n = c.CodEmp;"
            )
            .is_empty()
        );
        // Na tela e no relatório outra regra pode ler o cursor.
        for context in [
            crate::builtins::Context::Sgi,
            crate::builtins::Context::Report,
        ] {
            assert!(sem_uso(&regra(duas, "n = c.CodEmp;"), context).is_empty());
        }
    }

    #[test]
    fn senior_sql_2_so_vale_na_regra_que_o_usa() {
        let text = "definir cursor c;\nc.SQL \"SELECT CodEmp FROM E070EMP, E999XXX \\\n\
                    WHERE Nada = 1 ORDER BY NomEmp\";";
        let checks = |senior_sql2| -> Vec<(CheckKind, std::string::String)> {
            let tree = crate::parse(text).unwrap();
            let symbols = crate::symbols::Symbols::build(&tree, text);
            let mut inherited = crate::form::Inherited::default();
            inherited.dictionaries = dicionarios();
            inherited.senior_sql2 = senior_sql2;
            let context = crate::builtins::Context::Report;
            crate::validate::validate(&tree, &symbols, text, context, &inherited)
                .into_iter()
                .map(|c| (c.kind, text[c.range].to_owned()))
                .collect()
        };
        assert!(checks(None).is_empty());
        // No SQL nativo a compilação não confere o FROM, e o banco recusa a tabela na execução.
        assert_eq!(
            checks(Some(false)),
            [(NativeUnknownTable, "E999XXX".to_owned())]
        );
        // O nome sem tabela não é cobrado enquanto uma tabela do FROM é desconhecida.
        assert_eq!(
            checks(Some(true)),
            [
                (Sql2UnknownTable, "E999XXX".to_owned()),
                (Sql2OrderBy, "NomEmp".to_owned())
            ]
        );
        // No ExecSql o SELECT tem as colunas e o ORDER BY conferidos.
        let exec = "ExecSql \"SELECT Nada FROM E070EMP ORDER BY NomEmp\";";
        let tree = crate::parse(exec).unwrap();
        let symbols = crate::symbols::Symbols::build(&tree, exec);
        let mut inherited = crate::form::Inherited::default();
        inherited.dictionaries = dicionarios();
        inherited.senior_sql2 = Some(true);
        let context = crate::builtins::Context::Report;
        let found: Vec<_> = crate::validate::validate(&tree, &symbols, exec, context, &inherited)
            .into_iter()
            .map(|c| (c.kind, &exec[c.range]))
            .collect();
        assert_eq!(
            found,
            [(Sql2UnknownSymbol, "Nada"), (Sql2OrderBy, "NomEmp")]
        );
    }

    #[test]
    fn execsql_com_e_sem_senior_sql_2() {
        let text = "definir numero nErr; definir alfa aMsg;\n\
                    ExecSql \"UPDATE E070EMP SET Nada = :nErr WHERE CodEmp = :nDepois\";\n\
                    ExecSqlEx(\"DELETE FROM E999XXX WHERE A = :nSolto\", nErr, aMsg);\n\
                    ExecSql \"SELECT Nada FROM E999XXX\";\nExecSql aMsg;\nnDepois = 1;";
        let checks = |senior_sql2, context| -> Vec<(CheckKind, std::string::String)> {
            let tree = crate::parse(text).unwrap();
            let symbols = crate::symbols::Symbols::build(&tree, text);
            let mut inherited = crate::form::Inherited::default();
            inherited.dictionaries = dicionarios();
            inherited.senior_sql2 = senior_sql2;
            crate::validate::validate(&tree, &symbols, text, context, &inherited)
                .into_iter()
                .filter(|c| c.kind != Unused)
                .map(|c| (c.kind, text[c.range].to_owned()))
                .collect()
        };
        let (rule, sgi) = (
            crate::builtins::Context::Rule,
            crate::builtins::Context::Sgi,
        );
        // No SQL nativo a compilação só confere o parâmetro do ExecSql, e só na regra comum. A
        // tabela que o dicionário não tem é aviso, porque o banco a recusa na execução.
        let parametro = vec![(CursorUnknownParameter, "nDepois".to_owned())];
        let tabelas = vec![
            (NativeUnknownTable, "E999XXX".to_owned()),
            (NativeUnknownTable, "E999XXX".to_owned()),
        ];
        assert_eq!(checks(None, rule), parametro);
        assert_eq!(
            checks(Some(false), rule),
            [parametro, tabelas.clone()].concat()
        );
        assert_eq!(checks(Some(false), sgi), tabelas);
        // Com o Senior SQL 2 o comando dos dois é lido, e o SELECT também.
        assert_eq!(
            checks(Some(true), sgi),
            [
                (Sql2UnknownField, "Nada".to_owned()),
                (Sql2UnknownTable, "E999XXX".to_owned()),
                (Sql2UnknownTable, "E999XXX".to_owned())
            ]
        );
    }

    #[test]
    fn campo_de_tabela_pelo_dicionario() {
        let ok = com_defs("aTxt = e070emp.NOMEMP; n = E070EMP.CodEmp + 1;");
        assert!(checks_com_dicionario(&ok).is_empty());
        let erro = com_defs("aTxt = E070EMP.CodEmp;");
        assert_eq!(
            checks_com_dicionario(&erro),
            [(AlfaAndNumber, "E070EMP.CodEmp")]
        );
        // Cursor definido na regra tem os campos do SQL, não do dicionário.
        let cursor = "definir alfa aTxt; definir cursor E070EMP;\naTxt = E070EMP.CodEmp;";
        assert!(checks_com_dicionario(cursor).is_empty());
        let teste = com_defs("aTxt = E070EMP.USU_Nova;");
        assert_eq!(
            checks_com_dicionario(&teste),
            [(OnlyInTest, "E070EMP.USU_Nova")]
        );
    }

    #[test]
    fn atribuicao_alfa() {
        let ok = com_defs("aTxt = \"x\" + aB + 'C'; aTxt = aB; aTxt = aSemDefinir + \"x\";");
        assert!(checks(&ok).is_empty());
        let casos = [
            ("aTxt = \"x\" + n;", AlfaAndNumber, "n"),
            ("aTxt = n;", AlfaAndNumber, "n"),
            ("aTxt = 5;", AlfaAndNumber, "5"),
            ("aTxt = d;", AlfaAndNumber, "d"),
            ("aTxt = (\"a\" + aB);", AlfaAndNumber, "("),
            ("aTxt = aB - \"x\";", AlfaOperator, "-"),
        ];
        for (text, kind, onde) in casos {
            let text = com_defs(text);
            assert_eq!(checks(&text), [(kind, onde)], "{text}");
        }
    }

    #[test]
    fn atribuicao_numerica() {
        assert!(
            checks(&com_defs(
                "n = d; n = 1 + n * 2; n = (aTxt = aB); n = (aTxt); n = -aTxt;"
            ))
            .is_empty()
        );
        let casos = [
            ("n = aTxt;", "aTxt"),
            ("n = 1 + aTxt;", "aTxt"),
            ("n = \"5\";", "\"5\""),
            ("n = 1 e aTxt;", "aTxt"),
            ("n = 1 ou aTxt;", "aTxt"),
        ];
        for (text, onde) in casos {
            let text = com_defs(text);
            assert_eq!(checks(&text), [(NumberAndAlfa, onde)], "{text}");
        }
    }

    #[test]
    fn comparacoes() {
        assert!(checks(&com_defs("se (aTxt = aB) { n = 1; }")).is_empty());
        let casos = [
            ("se (aTxt = 1) { n = 1; }", "1"),
            ("se (1 = aTxt) { n = 1; }", "aTxt"),
            ("se (n = aTxt) { n = 1; }", "aTxt"),
            ("se (aTxt = d) { n = 1; }", "d"),
        ];
        for (text, onde) in casos {
            let text = com_defs(text);
            assert_eq!(checks(&text), [(NumberAndAlfa, onde)], "{text}");
        }
        assert!(
            checks(&com_defs(
                "se (\"a\" = aTxt) { n = 1; } se (aTxt = 'A') { n = 1; }"
            ))
            .is_empty()
        );
        assert_eq!(
            checks(&com_defs("se (aTxt + \"x\" = aB) { n = 1; }")),
            [(AlfaOperatorInComparison, "+")]
        );
        assert_eq!(
            checks(&com_defs("se (\"a\" = \"b\") { n = 1; }")),
            [(TwoStringLiterals, "\"b\"")]
        );
    }

    #[test]
    fn chamada_de_funcao() {
        let base = "definir alfa aTxt; definir funcao f(numero p);\n";
        let tail = "\nfuncao f(numero p); { }";
        let caso = |chamada: &str| format!("{base}{chamada}{tail}");
        assert!(checks(&caso("f(1); f(aSemDefinir);")).is_empty());
        assert_eq!(checks(&caso("f(\"a\");")), [(AlfaArgument, "\"a\"")]);
        assert_eq!(checks(&caso("f(aTxt);")), [(AlfaArgument, "aTxt")]);
        assert_eq!(checks(&caso("f(1, 2);")), [(TooManyArguments, "f")]);
        assert_eq!(checks(&caso("f();")), [(TooFewArguments, "f")]);
    }

    #[test]
    fn declaracao_e_implementacao_diferentes_ficam_sem_conferencia() {
        let text =
            "definir funcao f(numero a);\nf(1, 2, 3);\nfuncao f(numero a, numero b, numero c); { }";
        assert!(checks(text).is_empty());
    }

    #[test]
    fn constante_no_parametro_end() {
        let text = "definir alfa a;\nAgluCtbContas(1, a); AgluCtbContas(1, \"x\");";
        assert_eq!(checks(text), [(ConstantInEndParameter, "\"x\"")]);
        let text = "definir numero x; definir funcao Dobra(numero n, numero end r);\n\
                    Dobra(5, x); Dobra(5, 3);\n\
                    funcao Dobra(numero n, numero end r); { r = n * 2; }";
        assert_eq!(checks(text), [(ConstantInEndParameter, "3")]);
    }

    #[test]
    fn parametro_alfa() {
        let text = "definir alfa aB; definir numero n; definir funcao g(alfa end pa);\n\
                    g(5); g(n); g(aB);\n\
                    funcao g(alfa end pa); { aB = pa; se (pa = \"a\") { n = 1; } n = pa; }";
        assert_eq!(
            checks(text),
            [
                (NumberArgument, "5"),
                (NumberArgument, "n"),
                (AlfaAndNumber, "pa"),
                (NumberAndAlfa, "\"a\""),
            ]
        );
    }
}
