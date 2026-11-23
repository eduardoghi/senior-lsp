# Regras da exportação

A exportação guarda o código de cada regra num arquivo `Rule.txt` ou `rule.txt`, menos nos modelos
de relatório, em que as regras ficam dentro dos JSON de cada modelo. A pasta diz onde a regra roda,
e isso muda as funções do ERP que ela pode chamar:

| Pasta | Arquivo | Regra |
|---|---|---|
| `Regras` | `Rule.txt` | regra comum, como a de identificador, com as funções comuns do ERP |
| `Formulários SGI` | `rule.txt` | regra de tela SGI, que ganha as funções de tela, os campos da tela e as funções e variáveis definidas nas regras que vêm antes dela |
| `Web Services` | `Rule.txt` | regra de web service, com as mesmas funções da regra comum |
| `Modelos` | os `.json` de cada modelo | regra de relatório, que ganha as funções de relatório, as entradas e os controles do modelo e as funções e variáveis definidas nas outras regras dele |

O código de uma regra de relatório também pode ficar fora do JSON, num arquivo `Modelos/<modelo>/regras/<json>.<evento>.txt`, com o `lines` da regra no JSON apontando para ele (`"lines": "regras/..."`). Esse formato serve para versionar os relatórios com o código das regras em texto. O servidor trata esse arquivo como regra de relatório, com as entradas e os controles do modelo e as funções e variáveis das outras regras dele, estejam elas em arquivo separado ou dentro de um JSON.

O servidor reconhece as pastas `Formulários SGI` e `Modelos`. Qualquer outro arquivo de regra conta
como regra comum, então renomear a pasta `Regras` não muda nada. Os outros tipos de
artefato não exportam regra. Num modelo de relatório, as referências e o renomear atravessam todas
as regras e todos os JSON do modelo. Antes das regras, o ERP define as entradas, como `ECodFil`, com o
tipo do cadastro, e as descrições como alfa. A alfa de um caractere vira número com o código do
caractere. Os totais valem como números, e as fórmulas também, porque o compilador cria como número
o nome sem `definir`. Memorando e código de barras imprimem a variável de mesmo nome que a regra
define. O nome das entradas e desses controles não se renomeia pela regra, porque vem do cadastro
do modelo.

## Identificador da regra

A regra comum roda num identificador de regra do ERP, como o `CPR-420APROC01`, que define
variáveis antes de chamar a regra e lê algumas de volta depois. A exportação não diz em qual
identificador a regra roda, porque essa ligação fica no cadastro do ERP. A diretiva
`senior-lsp-identificador`, num comentário da regra, informa isso ao servidor:

```text
@ senior-lsp-identificador CPR-420APROC01 @
```

Uma regra ligada a mais de um identificador cita todos, separados por espaço ou vírgula. Depois do
nome da diretiva, o completar oferece os códigos conhecidos, com a finalidade de cada um e o link
da página na documentação da Senior. As variáveis do catálogo, o tipo delas e a leitura de volta
vêm do que o ERP faz, e a descrição vem da documentação. Há um catálogo por versão do ERP,
começando pela 5.10.4.139, e o `erpVersion` do [`senior-lsp.json`](configuracao.md#arquivo-de-configuração)
escolhe qual vale. Por enquanto só entram os identificadores em que as variáveis, os tipos e a
leitura de volta conferem com a documentação, ou em que cada diferença com ela foi conferida de
novo no ERP.
Um código fora do catálogo é aceito quando tem o formato dos códigos (três letras, hífen e de 7 a
10 letras e números), e o que foge do formato vira SEN072.

Com a diretiva, as variáveis do identificador valem na regra como se ela as definisse, com o tipo
que o ERP usa. Elas entram na conferência de tipo, no completar e no hover, que mostra a descrição,
o link do identificador e se o ERP lê o valor de volta depois da regra. Um `definir` da própria
regra com o mesmo nome e o mesmo tipo vale antes. Com alfa onde o identificador passa número, ou o
contrário, a regra não compila (SEN101), e o erro só aparece ao compilar todas as regras, porque o
"Compilar arquivo" do editor de regras não tem o identificador. Algumas variáveis o ERP passa como
alfa num ponto de execução e como número em outro, ou conforme o item seja produto ou serviço. Essas
ficam sem conferência de tipo, e o hover avisa. Numa regra ligada a mais de um identificador, valem
as variáveis que todos definem com o mesmo tipo. Quando todos os códigos estão no catálogo, o nome
que não é variável deles conta como número, como o compilador cria.

Alguns identificadores também expõem à regra o registro de uma tabela, que a regra lê como
`TABELA.Campo`. O `GER-051DISPN01`, por exemplo, expõe o item da nota que está sendo incluído
(`E140IPV`, `E440IPC` e outros), e a regra lê `E140IPV.VlrBic`. A regra lê qualquer campo da
tabela, mas o ERP só copia de volta para o registro os campos que ele lista ao expor a tabela, e o
que a regra grava nos outros se perde. Sem lista, a tabela é só de leitura. Em alguns
identificadores, como o `VEN-120SUSPE01`, os campos de usuário (`USU_`) sempre voltam. O catálogo traz as
tabelas e os campos que voltam. Com a diretiva, o completar oferece as tabelas junto das variáveis
e, depois do ponto, os campos do dicionário, com os que voltam marcados. O SEN113 avisa o
`TABELA.Campo` de uma tabela que os identificadores da diretiva não expõem, e o SEN114 a gravação
num campo que o ERP não lê de volta e o campo que a tabela não tem no dicionário de dados. Sem o
dicionário configurado, conta como tabela o nome no formato `E999XXX`. Os dois avisos só saem
quando todos os códigos da diretiva estão no catálogo.

Outros identificadores criam uma variável para cada campo de uma tabela, com o prefixo `VS` na
frente do nome do campo. O `GER-075PROAO01`, por exemplo, cria `VSCodPro`, `VSDesPro` e as demais
da `E075PRO`. O catálogo guarda só a tabela e o prefixo, e o servidor monta as variáveis pelo
dicionário de dados configurado, com o tipo do campo. Assim os campos `USU_` da base também entram,
como no ERP. Em alguns identificadores de cadastro, como o `GER-085CADAS01`, o ERP lê essas
variáveis de volta, menos as da chave primária e as dos campos de auditoria. Em outros, o ERP troca
o nome de alguns campos por um nome comum a vários documentos, e o `NumPed` do pedido vira
`VSNumero`. Sem o dicionário, ou
sem a tabela nele, essas variáveis ficam de fora e o nome que não é variável do identificador
deixa de contar como número.

No `CPR-000INECM02` e no `CPR-000INECM12`, o ERP cria `CPRA_` + o caminho de cada tag do documento
recebido que o cliente escolheu, e o servidor aceita qualquer nome com esse prefixo, como alfa.

Em outros, como o `PAT-670MANRT01`, a quantidade de variáveis vem dos dados ou da regra, e o nome
leva um número (`PatACodCcu1`, `PatACodCcu2`...). O servidor aceita o prefixo com qualquer número,
com o tipo e a leitura de volta que o ERP usa, sem oferecer os nomes no completar.

## Arquivos fora da exportação

Um arquivo com outro nome, como um texto novo ainda sem salvar, é analisado quando o editor manda
a linguagem `lsp-senior`. O VS Code e o Kate mandam quando o arquivo está na linguagem LSP Senior,
escolhida à mão ou pelo nome. O plugin do Claude Code associa o servidor pela extensão `.txt`, então
lá só o nome `Rule.txt` vale.

Fora da pasta `Formulários SGI`, o tipo da regra pode ser trocado por arquivo. O `Rule.txt` começa
como regra comum e os outros arquivos começam com o tipo da opção `tipo_padrao`
(`comum`, `tela` ou `relatorio`), passada nas opções de inicialização. As ações de código do
arquivo trocam o tipo em qualquer editor, pelo comando `senior-lsp.tipoRegra`, que recebe o URI e o
tipo. O editor pergunta o tipo atual pelo pedido `senior-lsp/tipoRegra`, com o URI, e recebe o tipo
e se ele vem da pasta (`fixo`).

Num arquivo solto, a regra de tela ganha as funções de tela, mas não os campos da interface, que
vêm do `definition.json` da exportação. A de relatório ganha as funções de relatório, sem as
entradas e os controles do modelo. Os nomes que faltam valem como número, como qualquer nome sem
`definir`.

Numa tela SGI, o ERP compila todas as regras da interface juntas. Primeiro vem a regra da
interface, depois as ações da interface e, para cada tabela, a regra dela seguida das ações dela. O que uma regra define vale
nas seguintes. Tabelas e ações da interface vão em ordem alfabética, como a importação do
gerenciador grava, e as ações de cada tabela na ordem do `definition.json` dela. Os campos da tela
valem em todas as regras. Campo da interface fica com o nome do cadastro, campo de tabela com a
tabela na frente (`E160CTR_CodEmp`) e também com `_old` no fim, e `CodOpe`, `MsgErro`, `MsgAviso`
e `TelOpe` existem em toda tela.

Os nomes seguem as regras do compilador. Eles não diferenciam caixa, e um `definir` vale no
arquivo inteiro, inclusive antes dele e dentro de funções. O compilador cria como número o nome
sem `definir`, depois de procurar nas variáveis do sistema, como `DatSis` e `NomUsu`, que valem em
toda regra com o tipo delas. Na tela SGI e no relatório o servidor também trata o nome desconhecido
como número. Na regra de identificador ele fica sem verificação de tipo, porque cada identificador
traz variáveis próprias, a não ser que a [diretiva do identificador](#identificador-da-regra) diga
quais são.
