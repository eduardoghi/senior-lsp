// Download do binário do servidor do release do GitHub. Fica fora do extension.ts, sem o módulo
// vscode, para os testes rodarem direto no Node.
import { createHash, randomBytes } from "node:crypto";
import { existsSync } from "node:fs";
import { chmod, mkdir, readdir, rename, rm, stat, writeFile } from "node:fs/promises";
import * as path from "node:path";

export const REPO = "eduardoghi/senior-lsp";

/**
 * A limpeza só apaga o que não mudou há mais que isto. Um `.download` mais novo pode ser de outra
 * janela baixando, e um binário mais novo de outra versão pode ser o que outra janela, com outra
 * versão da extensão, acabou de publicar e vai iniciar.
 */
export const STALE_DOWNLOAD_MS = 60 * 60 * 1000;

/**
 * Limite de cada pedido ao GitHub, com o corpo. Sem ele um download parado deixaria a extensão
 * iniciando para sempre. É folgado porque o binário tem uns 10 MB e a rede pode ser lenta.
 */
export const DOWNLOAD_TIMEOUT_MS = 2 * 60 * 1000;

/** Esperas antes de tentar o rename de novo no Windows, em milissegundos. */
const RENAME_RETRIES_MS = [100, 200, 400, 800, 1600];

export interface Log {
    info(message: string): void;
    warn(message: string): void;
}

export interface Download {
    /** Pasta do binário, o armazenamento global da extensão. */
    dir: string;
    /** Versão da extensão, que é a do release baixado. */
    version: string;
    /** Alvo do Rust no nome do arquivo do release, como x86_64-unknown-linux-gnu. */
    target: string;
    /** `.exe` no Windows e vazio nos outros. */
    exe: string;
    /** Baixa a URL inteira, ou falha. */
    fetchBytes: (url: string) => Promise<Uint8Array>;
    log: Log;
    /** Relógio da limpeza, em milissegundos. */
    now?: () => number;
    /** O rename do arquivo, que os testes trocam para simular as falhas do Windows. */
    rename?: (from: string, to: string) => Promise<void>;
}

/**
 * Caminho do binário da versão, baixado do release quando ainda não está na pasta. O binário só
 * ganha o nome final depois de conferido pelo SHA-256, então o que já existe com esse nome vale.
 */
export async function ensureBinary(download: Download): Promise<string> {
    const { dir, version, target, exe } = download;
    const binary = path.join(dir, `senior-lsp-${version}${exe}`);
    if (existsSync(binary)) {
        return binary;
    }

    const url = `https://github.com/${REPO}/releases/download/v${version}/senior-lsp-${target}${exe}`;
    download.log.info(`baixando ${url}`);
    const [data, checksum] = await Promise.all([
        download.fetchBytes(url),
        download.fetchBytes(`${url}.sha256`),
    ]);
    const expected = new TextDecoder().decode(checksum).trim().split(/\s+/)[0].toLowerCase();
    if (!/^[0-9a-f]{64}$/.test(expected)) {
        throw new Error("o arquivo .sha256 do release não traz um SHA-256.");
    }
    if (createHash("sha256").update(data).digest("hex") !== expected) {
        throw new Error("o SHA-256 do binário baixado não confere com o do release.");
    }

    await mkdir(dir, { recursive: true });
    // Um nome só deste download, porque outra janela pode estar baixando a mesma versão.
    const tmp = `${binary}.${process.pid}-${randomBytes(6).toString("hex")}.download`;
    try {
        await writeFile(tmp, data, { flag: "wx" });
        await chmod(tmp, 0o755);
        await publish(tmp, binary, download.rename ?? rename);
    } finally {
        await rm(tmp, { force: true });
    }
    await removeOldFiles(dir, binary, download.log, download.now ?? Date.now);
    return binary;
}

/**
 * Dá ao arquivo conferido o nome final, de uma vez. Se outra janela já publicou a mesma versão,
 * fica o dela. No Windows o rename não troca um binário que outra janela já roda, e a falha com o
 * binário no lugar vale como publicado. Sem ele, a falha de acesso costuma ser o antivírus lendo o
 * arquivo recém-gravado, e o rename é tentado de novo algumas vezes.
 */
async function publish(
    tmp: string,
    binary: string,
    renameFile: (from: string, to: string) => Promise<void>,
): Promise<void> {
    for (const wait of [...RENAME_RETRIES_MS, undefined]) {
        if (existsSync(binary)) {
            return;
        }
        try {
            await renameFile(tmp, binary);
            return;
        } catch (error) {
            const code = (error as NodeJS.ErrnoException).code ?? "";
            if (existsSync(binary)) {
                return;
            }
            if (wait === undefined || !["EPERM", "EACCES", "EBUSY"].includes(code)) {
                throw error;
            }
            await new Promise((resolve) => setTimeout(resolve, wait));
        }
    }
}

/**
 * Apaga os binários de outras versões e os downloads interrompidos, que ficam na pasta a cada
 * versão nova da extensão, quando não mudam há mais que [`STALE_DOWNLOAD_MS`]. Um que não pôde ser
 * apagado, como o que outra janela ainda roda no Windows, fica para o próximo download.
 */
export async function removeOldFiles(
    dir: string,
    keep: string,
    log: Log,
    now: () => number,
): Promise<void> {
    let names: string[];
    try {
        names = await readdir(dir);
    } catch {
        return;
    }
    for (const name of names) {
        const file = path.join(dir, name);
        if (!name.startsWith("senior-lsp-") || file === keep) {
            continue;
        }
        // O que outra janela acabou de publicar ou apagar some antes do stat.
        const modified = await stat(file).then((s) => s.mtimeMs, () => undefined);
        if (modified === undefined || now() - modified < STALE_DOWNLOAD_MS) {
            continue;
        }
        try {
            await rm(file, { force: true });
            log.info(`apagado ${file}`);
        } catch (error) {
            log.warn(`não foi possível apagar ${file}: ${error}`);
        }
    }
}

export async function fetchBytes(url: string, timeoutMs = DOWNLOAD_TIMEOUT_MS): Promise<Uint8Array> {
    try {
        const response = await fetch(url, { signal: AbortSignal.timeout(timeoutMs) });
        if (!response.ok) {
            throw new Error(`não foi possível baixar ${url} (HTTP ${response.status}).`);
        }
        return new Uint8Array(await response.arrayBuffer());
    } catch (error) {
        if (error instanceof Error && error.name === "TimeoutError") {
            throw new Error(`o download de ${url} passou de ${timeoutMs / 1000} segundos.`);
        }
        throw error;
    }
}
