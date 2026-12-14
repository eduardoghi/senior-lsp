// Testes do download do binário (out/download.js), sem o VS Code. Rode com npm run test:unit,
// depois do npm run compile.
const assert = require("node:assert/strict");
const { createHash } = require("node:crypto");
const { fork } = require("node:child_process");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { after, test } = require("node:test");
const http = require("node:http");
const { ensureBinary, fetchBytes, removeOldFiles, STALE_DOWNLOAD_MS } = require("../out/download.js");

const VERSION = "9.9.9";
const TARGET = "x86_64-unknown-linux-gnu";
const BINARY = Buffer.alloc(4 << 20, 7);
const SHA = createHash("sha256").update(BINARY).digest("hex");
const silent = { info() {}, warn() {} };

const dirs = [];
after(() => {
    for (const dir of dirs) {
        fs.rmSync(dir, { recursive: true, force: true });
    }
});

function tempDir() {
    const dir = fs.mkdtempSync(path.join(os.tmpdir(), "senior-lsp-download-"));
    dirs.push(dir);
    return dir;
}

/** O release falso, com as URLs pedidas e um passo opcional antes de cada resposta. */
function release({ binary = BINARY, checksum = `${SHA}  senior-lsp-${TARGET}\n`, before } = {}) {
    const urls = [];
    const fetchBytes = async (url) => {
        urls.push(url);
        if (before) {
            await before(url);
        }
        return new Uint8Array(url.endsWith(".sha256") ? Buffer.from(checksum) : binary);
    };
    return { urls, fetchBytes };
}

function download(dir, fetchBytes, extra = {}) {
    return ensureBinary({ dir, version: VERSION, target: TARGET, exe: "", fetchBytes, log: silent, ...extra });
}

/** Arquivos da pasta, sem a ordem do sistema. */
function files(dir) {
    return fs.existsSync(dir) ? fs.readdirSync(dir).sort() : [];
}

test("baixa, confere e publica o binário executável, e depois usa o da pasta", async () => {
    const dir = tempDir();
    const { urls, fetchBytes } = release();
    const binary = await download(dir, fetchBytes);
    assert.equal(binary, path.join(dir, `senior-lsp-${VERSION}`));
    assert.deepEqual(fs.readFileSync(binary), BINARY);
    // No Windows o modo não tem o bit de execução.
    if (process.platform !== "win32") {
        assert.ok(fs.statSync(binary).mode & 0o100);
    }
    assert.deepEqual(files(dir), [`senior-lsp-${VERSION}`]);
    assert.deepEqual(urls.sort(), [
        `https://github.com/eduardoghi/senior-lsp/releases/download/v${VERSION}/senior-lsp-${TARGET}`,
        `https://github.com/eduardoghi/senior-lsp/releases/download/v${VERSION}/senior-lsp-${TARGET}.sha256`,
    ]);

    const again = release();
    assert.equal(await download(dir, again.fetchBytes), binary);
    assert.deepEqual(again.urls, []);
});

test("SHA-256 diferente ou fora do formato não deixa nada na pasta", async () => {
    for (const [options, message] of [
        [{ binary: Buffer.alloc(16, 1) }, /não confere/],
        [{ checksum: "" }, /não traz um SHA-256/],
        [{ checksum: "<html>Not Found</html>" }, /não traz um SHA-256/],
    ]) {
        const dir = tempDir();
        await assert.rejects(download(dir, release(options).fetchBytes), message);
        assert.deepEqual(files(dir), []);
    }
    // O SHA-256 em maiúsculas também vale.
    const dir = tempDir();
    const upper = release({ checksum: SHA.toUpperCase() });
    assert.deepEqual(fs.readFileSync(await download(dir, upper.fetchBytes)), BINARY);
});

test("falha no download não deixa nada na pasta", async () => {
    const dir = tempDir();
    const fetchBytes = async (url) => {
        throw new Error(`não foi possível baixar ${url} (HTTP 404).`);
    };
    await assert.rejects(download(dir, fetchBytes), /HTTP 404/);
    assert.deepEqual(files(dir), []);
});

test("downloads ao mesmo tempo no mesmo processo publicam um binário inteiro", async () => {
    const dir = tempDir();
    // Cada resposta espera a vez de outra chamada, para as gravações se cruzarem.
    const { fetchBytes } = release({ before: () => new Promise((resolve) => setImmediate(resolve)) });
    const results = await Promise.all(
        Array.from({ length: 8 }, async () => {
            const binary = await download(dir, fetchBytes);
            // O que a chamada devolve já está inteiro no momento em que ela devolve.
            return [binary, fs.readFileSync(binary).equals(BINARY)];
        }),
    );
    for (const [binary, whole] of results) {
        assert.equal(binary, path.join(dir, `senior-lsp-${VERSION}`));
        assert.ok(whole);
    }
    assert.deepEqual(files(dir), [`senior-lsp-${VERSION}`]);
});

test("downloads ao mesmo tempo em vários processos publicam um binário inteiro", async () => {
    const dir = tempDir();
    const source = path.join(tempDir(), "binario");
    fs.writeFileSync(source, BINARY);
    const worker = path.join(__dirname, "download-worker.js");
    const outcomes = await Promise.all(
        Array.from(
            { length: 6 },
            () =>
                new Promise((resolve, reject) => {
                    const child = fork(worker, [dir, source, SHA], { stdio: ["ignore", "ignore", "pipe", "ipc"] });
                    child.on("message", resolve);
                    child.on("error", reject);
                    child.on("exit", (code) => code !== 0 && reject(new Error(`processo saiu com ${code}`)));
                }),
        ),
    );
    for (const outcome of outcomes) {
        assert.deepEqual(outcome, { ok: true, whole: true });
    }
    assert.deepEqual(files(dir), [`senior-lsp-${VERSION}`]);
});

test("binário publicado por outra janela durante o download vale", async () => {
    const dir = tempDir();
    const binary = path.join(dir, `senior-lsp-${VERSION}`);
    // A outra janela termina primeiro, depois da conferência do cache desta.
    const { fetchBytes } = release({
        before: async () => {
            fs.mkdirSync(dir, { recursive: true });
            fs.writeFileSync(binary, BINARY);
        },
    });
    assert.equal(await download(dir, fetchBytes), binary);
    assert.deepEqual(files(dir), [`senior-lsp-${VERSION}`]);
});

test("a limpeza apaga as outras versões e os downloads interrompidos", async () => {
    const dir = tempDir();
    const now = Date.UTC(2026, 11, 14, 12);
    const old = new Date(now - STALE_DOWNLOAD_MS - 1000);
    const recent = new Date(now - 1000);
    for (const name of ["senior-lsp-0.7.0", "senior-lsp-0.7.0.exe", "outro.txt"]) {
        fs.writeFileSync(path.join(dir, name), "x");
        fs.utimesSync(path.join(dir, name), old, old);
    }
    // O binário que outra janela, com outra versão da extensão, acabou de publicar fica.
    fs.writeFileSync(path.join(dir, "senior-lsp-9.9.10"), "x");
    fs.utimesSync(path.join(dir, "senior-lsp-9.9.10"), recent, recent);
    const stale = path.join(dir, `senior-lsp-${VERSION}.1-aaaa.download`);
    const running = path.join(dir, `senior-lsp-${VERSION}.2-bbbb.download`);
    fs.writeFileSync(stale, "x");
    fs.writeFileSync(running, "x");
    fs.utimesSync(stale, old, old);
    fs.utimesSync(running, recent, recent);

    await download(dir, release().fetchBytes, { now: () => now });
    assert.deepEqual(files(dir), [
        "outro.txt",
        "senior-lsp-9.9.10",
        `senior-lsp-${VERSION}`,
        `senior-lsp-${VERSION}.2-bbbb.download`,
    ]);

    // Pasta que não existe não é erro.
    await removeOldFiles(path.join(dir, "nao-existe"), "", silent, () => now);
});

/** Falha de rename com o código do sistema, como o Windows dá. */
function failure(code) {
    return Object.assign(new Error(`${code}: rename`), { code });
}

test("rename que falha por acesso é tentado de novo, e outras falhas não", async () => {
    // O antivírus segura o arquivo novo nas duas primeiras tentativas.
    let dir = tempDir();
    let attempts = 0;
    const flaky = async (from, to) => {
        attempts += 1;
        if (attempts <= 2) {
            throw failure("EPERM");
        }
        fs.renameSync(from, to);
    };
    const binary = await download(dir, release().fetchBytes, { rename: flaky });
    assert.equal(attempts, 3);
    assert.deepEqual(fs.readFileSync(binary), BINARY);
    assert.deepEqual(files(dir), [`senior-lsp-${VERSION}`]);

    // Outra janela publica durante a falha, e vale o binário dela.
    dir = tempDir();
    const published = async (from, to) => {
        fs.writeFileSync(to, BINARY);
        throw failure("EACCES");
    };
    assert.deepEqual(fs.readFileSync(await download(dir, release().fetchBytes, { rename: published })), BINARY);
    assert.deepEqual(files(dir), [`senior-lsp-${VERSION}`]);

    // Uma falha que não é de acesso não é tentada de novo, e não fica nada na pasta.
    dir = tempDir();
    attempts = 0;
    const full = async () => {
        attempts += 1;
        throw failure("ENOSPC");
    };
    await assert.rejects(download(dir, release().fetchBytes, { rename: full }), /ENOSPC/);
    assert.equal(attempts, 1);
    assert.deepEqual(files(dir), []);

    // A falha de acesso que não passa desiste depois das tentativas.
    dir = tempDir();
    attempts = 0;
    const locked = async () => {
        attempts += 1;
        throw failure("EBUSY");
    };
    await assert.rejects(download(dir, release().fetchBytes, { rename: locked }), /EBUSY/);
    assert.equal(attempts, 6);
    assert.deepEqual(files(dir), []);
});

test("o download do GitHub tem limite de tempo e confere o HTTP", async () => {
    const server = http.createServer((request, response) => {
        if (request.url === "/404") {
            response.writeHead(404).end();
        }
        // Os outros pedidos ficam sem resposta.
    });
    await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
    const base = `http://127.0.0.1:${server.address().port}`;
    try {
        await assert.rejects(fetchBytes(`${base}/parado`, 200), /passou de 0.2 segundos/);
        await assert.rejects(fetchBytes(`${base}/404`), /HTTP 404/);
    } finally {
        server.closeAllConnections();
        server.close();
    }
});
