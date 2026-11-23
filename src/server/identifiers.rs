//! A diretiva `@ senior-lsp-identificador ... @`, com o completar dos códigos pelo catálogo dos
//! identificadores de regra, e as variáveis que os identificadores definem, no completar e no
//! hover.

use lsp_types::{
    CompletionItem, CompletionItemKind, CompletionTextEdit, Documentation, Hover, MarkupContent,
    MarkupKind, TextEdit,
};
use text_size::{TextRange, TextSize};

use super::directives::IDENTIFIER;
use super::navigation::Context;
use crate::SyntaxKind;

/// Tamanho do começo da finalidade que vai ao lado do código na lista.
const DETAIL_CHARS: usize = 80;

fn is_separator(c: char) -> bool {
    c.is_whitespace() || c == ','
}

fn is_code_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '-'
}

impl Context<'_> {
    /// Os identificadores do catálogo quando o cursor está depois do nome da diretiva
    /// `senior-lsp-identificador`, menos os que a diretiva já cita. `None` fora dela, para o
    /// completar da regra seguir.
    pub(crate) fn identifier_completion(&self, offset: TextSize) -> Option<Vec<CompletionItem>> {
        let text = &self.doc.text;
        let tokens = self.doc.tree.tokens();
        let lo = tokens.starting_before(offset);
        let i = lo.checked_sub(1)?;
        let range = tokens.range(i);
        let raw = &text[range];
        let (open, closed) = match tokens.kind(i) {
            SyntaxKind::AtComment => (1, raw.len() >= 2 && raw.ends_with('@')),
            SyntaxKind::BlockComment => (2, raw.len() >= 4 && raw.ends_with("*/")),
            _ => return None,
        };
        let inner_start = range.start() + TextSize::new(open);
        // O comentário ainda sem fechar, enquanto a pessoa digita, vai até o fim do token.
        let inner_end = if closed {
            range.end() - TextSize::new(open)
        } else {
            range.end()
        };
        if offset > inner_end {
            return None;
        }
        // Com o cursor dentro do delimitador que abre, como entre o `/` e o `*`, o começo passa do
        // cursor e não há texto antes dele.
        let before = text.get(usize::from(inner_start)..usize::from(offset))?;
        let first = before.trim_start_matches(is_separator);
        // O nome da diretiva precisa estar escrito inteiro, com um separador depois.
        let name_end = first.find(is_separator)?;
        if !first[..name_end].eq_ignore_ascii_case(IDENTIFIER) {
            return None;
        }
        let prefix_len = before.len() - before.trim_end_matches(is_code_char).len();
        let prefix = &before[before.len() - prefix_len..];
        let after = &text[usize::from(offset)..usize::from(inner_end)];
        let tail = after.len() - after.trim_start_matches(is_code_char).len();
        let word = TextRange::new(
            offset - TextSize::new(prefix_len as u32),
            offset + TextSize::new(tail as u32),
        );
        // Os códigos que a diretiva já cita, fora o que está sendo escrito.
        let inner = &text[usize::from(inner_start)..usize::from(inner_end)];
        let word_in_inner =
            usize::from(word.start() - inner_start)..usize::from(word.end() - inner_start);
        let written: Vec<String> = [&inner[..word_in_inner.start], &inner[word_in_inner.end..]]
            .iter()
            .flat_map(|part| part.split(is_separator))
            .map(str::to_ascii_uppercase)
            .collect();
        let edit_range = self.range(word);
        let items = self
            .doc
            .inherited
            .catalog()
            .identifiers()
            .iter()
            .filter(|identifier| {
                identifier
                    .code
                    .get(..prefix.len())
                    .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
                    && !written.iter().any(|w| w == identifier.code)
            })
            .map(|identifier| {
                let detail = match identifier.purpose.char_indices().nth(DETAIL_CHARS) {
                    Some((cut, _)) => format!("{}…", identifier.purpose[..cut].trim_end()),
                    None => identifier.purpose.to_owned(),
                };
                let documentation = format!(
                    "{}\n\n{} variáveis. [Documentação da Senior]({})",
                    identifier.purpose,
                    identifier.variables.len(),
                    identifier.url()
                );
                CompletionItem {
                    label: identifier.code.to_owned(),
                    kind: Some(CompletionItemKind::VALUE),
                    detail: Some(detail),
                    documentation: Some(Documentation::MarkupContent(MarkupContent {
                        kind: MarkupKind::Markdown,
                        value: documentation,
                    })),
                    // O hífen não é letra para o editor, que trocaria só o pedaço depois dele.
                    text_edit: Some(CompletionTextEdit::Edit(TextEdit {
                        range: edit_range,
                        new_text: identifier.code.to_owned(),
                    })),
                    ..CompletionItem::default()
                }
            })
            .collect();
        Some(items)
    }
}

/// Tipo da variável como se escreve no `definir`, ou os dois quando o identificador passa um ou
/// outro.
fn type_word(ty: Option<crate::symbols::VarType>) -> &'static str {
    match ty {
        Some(crate::symbols::VarType::Alfa) => "alfa",
        Some(crate::symbols::VarType::Numero) => "numero",
        Some(crate::symbols::VarType::Data) => "data",
        None => "alfa ou numero",
    }
}

/// Texto do hover e da documentação do completar de uma variável de identificador.
fn variable_markdown(
    variable: &crate::builtins::IdentifierVariable,
    identifiers: &[&crate::builtins::Identifier],
) -> String {
    let links: Vec<String> = identifiers
        .iter()
        .map(|i| format!("[{}]({})", i.code, i.url()))
        .collect();
    let origem = if links.len() == 1 {
        format!("Variável do identificador {}", links[0])
    } else {
        format!("Variável dos identificadores {}", links.join(", "))
    };
    let mut value = format!(
        "```lsp\n{} {}\n```\n{origem}.",
        type_word(variable.ty),
        variable.name
    );
    if !variable.description.is_empty() {
        value.push_str(&format!(" {}", variable.description));
        if !variable.description.ends_with(['.', '?', '!']) {
            value.push('.');
        }
    }
    if variable.ty.is_none() {
        value.push_str(
            " O ERP passa alfa em alguns pontos de execução e número em outros, e o tipo não é \
             conferido.",
        );
    }
    if variable.returns {
        value.push_str(" O ERP lê o valor de volta depois da regra.");
    }
    value
}

impl Context<'_> {
    /// Itens do completar das variáveis dos identificadores da diretiva que começam com `prefix`
    /// e não estão em `seen`, que recebe os nomes delas.
    pub(crate) fn identifier_variable_items(
        &self,
        matches: &dyn Fn(&str) -> bool,
        seen: &mut rustc_hash::FxHashSet<String>,
    ) -> Vec<CompletionItem> {
        let scope = &self.doc.inherited.identifiers;
        let mut items: Vec<CompletionItem> = scope
            .variables()
            .filter(|v| matches(&v.name) && seen.insert(v.name.to_uppercase()))
            .map(|v| CompletionItem {
                label: v.name.to_string(),
                kind: Some(CompletionItemKind::VARIABLE),
                detail: Some(format!("{} {}", type_word(v.ty), v.name)),
                documentation: Some(Documentation::MarkupContent(MarkupContent {
                    kind: MarkupKind::Markdown,
                    value: variable_markdown(v, &scope.identifiers),
                })),
                // Junto das variáveis de outras regras, depois das do arquivo.
                sort_text: Some(format!("1{}", v.name.to_lowercase())),
                ..CompletionItem::default()
            })
            .collect();
        let codes = scope
            .identifiers
            .iter()
            .map(|i| i.code)
            .collect::<Vec<_>>()
            .join(", ");
        for table in scope.tables() {
            if !matches(table.name) || !seen.insert(table.name.to_uppercase()) {
                continue;
            }
            let dictionaries = &self.doc.inherited.dictionaries;
            let description = dictionaries
                .table(table.name)
                .map(|t| t.description.as_str());
            items.push(table_item(
                table.name,
                &codes,
                description.unwrap_or_default(),
            ));
        }
        items
    }

    /// Hover do nome que é variável de um identificador da diretiva, quando o arquivo não o
    /// define.
    pub(crate) fn identifier_variable_hover(&self, offset: TextSize) -> Option<Hover> {
        let tree = &self.doc.tree;
        let (node, callee) = super::navigation::name_at(tree, offset)?;
        if callee {
            return None;
        }
        let range = tree.text_range(node);
        let scope = &self.doc.inherited.identifiers;
        let variable = scope.variable(&self.doc.text[range])?;
        Some(self.markup(range, variable_markdown(variable, &scope.identifiers)))
    }
}

/// Item do completar de uma tabela exposta pelos identificadores `codes`, com a descrição do
/// dicionário quando há.
fn table_item(name: &str, codes: &str, description: &str) -> CompletionItem {
    CompletionItem {
        label: name.to_owned(),
        kind: Some(CompletionItemKind::STRUCT),
        detail: Some(format!("tabela exposta pelo identificador {codes}")),
        documentation: (!description.is_empty())
            .then(|| Documentation::String(description.to_owned())),
        // Junto das variáveis do identificador.
        sort_text: Some(format!("1{}", name.to_lowercase())),
        ..CompletionItem::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn item_da_tabela_exposta() {
        let item = table_item("E140IPV", "VEN-140ALPES01", "Itens de produto da nota");
        assert_eq!(item.label, "E140IPV");
        assert_eq!(item.kind, Some(CompletionItemKind::STRUCT));
        assert_eq!(item.sort_text.as_deref(), Some("1e140ipv"));
        assert_eq!(
            item.documentation,
            Some(Documentation::String("Itens de produto da nota".to_owned()))
        );
        assert_eq!(
            table_item("E140IPV", "VEN-140ALPES01", "").documentation,
            None
        );
    }
}
