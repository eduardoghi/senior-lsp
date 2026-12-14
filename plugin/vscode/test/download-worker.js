// Uma janela do VS Code baixando o binário, para o teste de vários processos ao mesmo tempo. O
// release falso lê o binário de um arquivo. Responde ao processo pai se o download deu certo e se
// o binário estava inteiro quando a chamada devolveu.
const fs = require("node:fs");
const { ensureBinary } = require("../out/download.js");

const [dir, source, sha] = process.argv.slice(2);
const fetchBytes = async (url) => new Uint8Array(url.endsWith(".sha256") ? Buffer.from(sha) : fs.readFileSync(source));

ensureBinary({
    dir,
    version: "9.9.9",
    target: "x86_64-unknown-linux-gnu",
    exe: "",
    fetchBytes,
    log: { info() {}, warn() {} },
})
    .then((binary) => {
        const whole = fs.readFileSync(binary).equals(fs.readFileSync(source));
        process.send({ ok: true, whole }, () => process.exit(0));
    })
    .catch((error) => process.send({ ok: false, error: String(error) }, () => process.exit(0)));
