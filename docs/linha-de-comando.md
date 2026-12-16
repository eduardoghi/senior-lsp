# Linha de comando

O `senior-lsp check` confere as regras sem editor, para usar no terminal e no CI. A análise é a
mesma da opção `analisar_pasta` do servidor, com o tipo de cada regra escolhido pela pasta, os
dicionários de dados, o `senior-lsp.json` e as diretivas `senior-lsp-disable`, e dá os mesmos
diagnósticos que o editor mostra.

```sh
senior-lsp check --tbs sapiens.tbs
senior-lsp check "Formulários SGI/interface/F1" Regras/Exemplo/Rule.txt
```

Sem caminho, confere a pasta atual. Numa pasta entram os arquivos que a análise da pasta do
servidor confere, os `Rule.txt`, os JSON de `Modelos` e as regras separadas dos modelos (as de
`Modelos/<modelo>/regras`). Um arquivo citado direto é conferido com o resto do formulário SGI ou do
modelo dele, então a ação de um formulário continua vendo as funções da regra do formulário, e a
regra separada de um modelo, as do `Base_Structure.json`. Um `.txt` com outro nome vale como regra
do `--tipo`. Os caminhos podem se sobrepor, como uma pasta e um arquivo dentro dela, e cada arquivo
é conferido uma vez.

| Opção | Padrão | O que faz |
| --- | --- | --- |
| `--tbs <arquivo>` | `SENIOR_LSP_TBS_PRODUCAO` | dicionário de dados de produção |
| `--tbs-teste <arquivo>` | `SENIOR_LSP_TBS_TESTE` | dicionário de dados da base de teste |
| `--tipo comum\|tela\|relatorio` | `comum` | tipo do `.txt` que não se chama `Rule.txt` e não está numa pasta que define o tipo |
| `--formato texto\|json\|sarif` | `texto` | formato da saída |
| `--nivel erro\|aviso\|info\|dica` | `aviso` | nível mínimo mostrado |
| `--falhar-em erro\|aviso` | `erro` | nível que faz sair com 1 |

O `--nivel` muda só o que aparece. O código de saída e o resumo contam todos os diagnósticos,
então `--nivel erro --falhar-em aviso` sai com 1 por um aviso que não aparece.

## Código de saída

| Código | Quando |
| --- | --- |
| 0 | nenhum diagnóstico no nível do `--falhar-em` ou acima |
| 1 | algum diagnóstico no nível do `--falhar-em` ou acima |
| 2 | a checagem não rodou por inteiro |

O 2 vale mais que o 1. Ele sai com argumento inválido, caminho que não existe, arquivo citado que
não é regra nem JSON de modelo, pasta ou arquivo que não pôde ser lido (inclusive a regra com um
byte que o cp1252 não usa), dicionário que não carregou, `senior-lsp.json` inválido ou com chave,
código ou nível desconhecido, nenhuma regra encontrada, arquivo que ficou fora da análise por erro
interno e saída que não pôde ser escrita inteira, como num disco cheio ou num `| head` que fechou
antes do fim. O motivo vai para o stderr, e no JSON e no SARIF também vai na saída. Os outros
arquivos são conferidos do mesmo jeito.

Também sai com 2 quando um arquivo que monta o contexto de outro existe e não pôde ser lido ou é um
JSON com a sintaxe errada, como a regra do formulário SGI de onde vêm as funções de uma ação, outro
JSON ou uma regra separada do modelo, o `General_Infos.json` com a opção do Senior SQL 2 e o
`Port.json` de um web service. O editor segue sem ele, e os diagnósticos da regra que dependia dele
podem estar errados, como uma função do formulário acusada como inexistente. O arquivo que não
existe não conta. Também não contam como erro de sintaxe os dois caracteres de controle que a
exportação grava sem escape dentro dos textos dos modelos e o ERP lê, o DC1 (U+0011) no fim do
`database_id` e o NUL como texto inteiro de um `val_str`. Qualquer outro caractere de controle
dentro de um texto é erro.

## Posições

Linha e coluna começam em 1. A coluna conta caracteres, como uma pessoa conta e como o editor
mostra na barra de status. Um acento é um caractere, e um emoji também, embora seja dois no UTF-16
do protocolo LSP e quatro bytes no UTF-8. A tabulação conta como um caractere. O fim do trecho é a
posição logo depois do último caractere.

## Texto

Uma linha por diagnóstico, no formato que os editores e o `grep` entendem, e o lugar relacionado,
quando há, na linha seguinte com recuo. O resumo vai para o stderr.

```text
Regras/Exemplo/Rule.txt:12:5: erro SEN052: Não há função com esse nome no ERP nem definir funcao no arquivo.
Regras/Exemplo/Rule.txt:20:17: aviso SEN115: O campo CodEmp está em mais de uma tabela do FROM (E070EMP e E070FIL).
1 arquivo analisado, 1 erro, 1 aviso, 0 infos e 0 dicas.
```

O caminho é relativo à pasta atual quando o arquivo está dentro dela.

## JSON

```json
{
  "versao": 1,
  "arquivos": [
    {
      "caminho": "Regras/Exemplo/Rule.txt",
      "diagnosticos": [
        {
          "codigo": "SEN052",
          "nivel": "erro",
          "mensagem": "Não há função com esse nome no ERP nem definir funcao no arquivo.",
          "inicio": { "linha": 12, "coluna": 5 },
          "fim": { "linha": 12, "coluna": 15 },
          "relacionados": []
        }
      ]
    }
  ],
  "falhas": [],
  "resumo": { "arquivos": 1, "erros": 1, "avisos": 0, "infos": 0, "dicas": 0 }
}
```

O `arquivos` traz só os arquivos com diagnóstico no `--nivel`, e o `resumo` conta todos os arquivos
conferidos e todos os diagnósticos. Cada falha tem `caminho`, que é `null` quando o problema não é
de um arquivo, e `mensagem`. O `versao` muda quando um campo sai ou muda de sentido.

## SARIF

O `--formato sarif` escreve um [SARIF 2.1.0](https://docs.oasis-open.org/sarif/sarif/v2.1.0/sarif-v2.1.0.html),
que o GitHub Code Scanning e outras ferramentas de análise leem. Os caminhos são relativos à pasta
atual (`%SRCROOT%`), e a coluna conta caracteres (`columnKind` `unicodeCodePoints`). Cada código
usado vira uma regra, com a descrição da [tabela dos diagnósticos](diagnosticos.md). O erro e o
aviso ficam com o mesmo nível no SARIF, e a info e a dica viram `note`. Uma falha vai em
`toolExecutionNotifications`, com o `executionSuccessful` falso.

### GitHub Actions

O exemplo confere as regras do repositório a cada push e a cada pull request e mostra os
diagnósticos na aba Security e nas linhas alteradas do pull request. O dicionário de dados é
opcional. Sem ele, ficam de fora as conferências dos campos e das tabelas.

```yaml
name: Regras

on:
  push:
    branches: [main]
  pull_request:

permissions:
  contents: read
  security-events: write

jobs:
  senior-lsp:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v7
      # A versão fixa evita que um release novo mude a checagem sem aviso.
      - name: Baixa o senior-lsp
        env:
          URL: https://github.com/eduardoghi/senior-lsp/releases/download/v0.9.0
          BINARIO: senior-lsp-x86_64-unknown-linux-gnu
        run: |
          curl -fsSLO "$URL/$BINARIO"
          curl -fsSLO "$URL/$BINARIO.sha256"
          sha256sum -c "$BINARIO.sha256"
          mv "$BINARIO" senior-lsp
          chmod +x senior-lsp
      - name: Confere as regras
        run: ./senior-lsp check --formato sarif > senior-lsp.sarif
      # Envia também quando a checagem achou erro, que é quando mais interessa.
      - name: Envia ao Code Scanning
        if: success() || failure()
        uses: github/codeql-action/upload-sarif@v4
        with:
          sarif_file: senior-lsp.sarif
          category: senior-lsp
```

Para só falhar o job, sem o Code Scanning, basta o `./senior-lsp check`, que escreve em texto e sai
com 1 quando há erro. O Code Scanning precisa do GitHub Advanced Security nos repositórios
privados.
