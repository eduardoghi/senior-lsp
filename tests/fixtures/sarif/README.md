# Esquema do SARIF 2.1.0

O `sarif-schema-2.1.0.json` é o esquema oficial do SARIF 2.1.0 com a errata 01, publicado pelo
OASIS em <https://docs.oasis-open.org/sarif/sarif/v2.1.0/errata01/os/schemas/sarif-schema-2.1.0.json>.
O teste `sarif_valido_para_o_github` valida a saída do `senior-lsp check --formato sarif` contra
ele, sem baixar nada. O esquema só é usado nos testes e não vai no binário.

O arquivo é redistribuído sem alteração, com o aviso de direitos autorais e os termos do OASIS no
[NOTICE](NOTICE), como os termos pedem. Ele não segue a licença MIT do resto do repositório. Para
conferir que é o original, o SHA-256 é
`c3b4bb2d6093897483348925aaa73af03b3e3f4bd4ca38cef26dcb4212a2682e`, e o `.gitattributes` impede
que o Git troque as quebras de linha dele.
