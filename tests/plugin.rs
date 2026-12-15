//! O script do plugin baixa o binário pela versão escrita nele. Se ela não andar junto com a do
//! Cargo.toml e a do plugin.json, o plugin baixa um release que não é o desta versão.

#[test]
fn versoes_do_plugin_iguais_a_do_cargo() {
    let version = env!("CARGO_PKG_VERSION");
    let script = include_str!("../plugin/claude-code/server/senior-lsp");
    assert!(
        script.lines().any(|l| l == format!("VERSION={version}")),
        "o script do plugin não está na versão {version}"
    );
    let manifest = include_str!("../plugin/claude-code/.claude-plugin/plugin.json");
    assert!(
        manifest.contains(&format!("\"version\": \"{version}\"")),
        "o plugin.json não está na versão {version}"
    );
}

/// Os testes rodam em paralelo, e o processo criado por um herda os arquivos que outro tem abertos
/// para escrita até o exec dele. Executar um script nessa hora falha com `Text file busy`
/// (ETXTBSY). Gravar os scripts e criar os processos com esta trava evita a sobreposição.
#[cfg(target_os = "linux")]
static FILES: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(target_os = "linux")]
fn files_lock() -> std::sync::MutexGuard<'static, ()> {
    FILES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// O script do plugin numa pasta sem clone em volta, com um `curl` falso na frente do `PATH` que
/// serve os arquivos de `release` e anota cada chamada em `chamadas`.
#[cfg(target_os = "linux")]
struct Launcher {
    dir: std::path::PathBuf,
    only_bin: bool,
}

#[cfg(target_os = "linux")]
impl Launcher {
    fn new(name: &str) -> Self {
        use std::os::unix::fs::PermissionsExt;
        let _files = files_lock();
        let dir =
            std::env::temp_dir().join(format!("senior-lsp-launcher-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for sub in ["plugin/claude-code/server", "bin", "release", "data"] {
            std::fs::create_dir_all(dir.join(sub)).unwrap();
        }
        let script = dir.join("plugin/claude-code/server/senior-lsp");
        std::fs::write(
            &script,
            include_str!("../plugin/claude-code/server/senior-lsp"),
        )
        .unwrap();
        // O curl falso pega o arquivo pelo nome no fim da URL. Sem ele, falha como o curl -f.
        let curl = r#"#!/bin/sh
echo "$*" >> "$LAUNCHER_DIR/chamadas"
while [ $# -gt 1 ]; do
    case "$1" in -o) out=$2; shift ;; esac
    shift
done
file="$LAUNCHER_DIR/release/${1##*/}"
[ -f "$file" ] || exit 22
cp "$file" "$out"
"#;
        let fake = dir.join("bin/curl");
        std::fs::write(&fake, curl).unwrap();
        for path in [&script, &fake] {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        Launcher {
            dir,
            only_bin: false,
        }
    }

    /// Põe no release um binário que imprime os argumentos, e o SHA-256 dele ou o `sha` dado.
    fn release(&self, sha: Option<&str>) {
        let name = "senior-lsp-x86_64-unknown-linux-gnu";
        let binary = "#!/bin/sh\necho \"servidor $*\"\n";
        std::fs::write(self.dir.join("release").join(name), binary).unwrap();
        let hash = sha.map_or_else(|| sha256(binary.as_bytes()), str::to_owned);
        std::fs::write(
            self.dir.join("release").join(format!("{name}.sha256")),
            format!("{hash}  {name}\n"),
        )
        .unwrap();
    }

    /// Troca o `curl` por um `wget` falso e deixa no `PATH` só a pasta `bin`, com as ferramentas
    /// que o script usa, para ele não achar o `curl` do sistema. O `timeout` falso anota a chamada
    /// e roda o de verdade.
    fn without_curl(&mut self) {
        use std::os::unix::fs::PermissionsExt;
        let _files = files_lock();
        let bin = self.dir.join("bin");
        std::fs::remove_file(bin.join("curl")).unwrap();
        for tool in [
            "uname",
            "dirname",
            "mkdir",
            "mktemp",
            "cut",
            "sha256sum",
            "chmod",
            "mv",
            "rm",
            "cp",
        ] {
            let found = std::env::split_paths(&std::env::var_os("PATH").unwrap())
                .map(|dir| dir.join(tool))
                .find(|path| path.is_file())
                .unwrap();
            std::os::unix::fs::symlink(found, bin.join(tool)).unwrap();
        }
        let real_timeout = std::env::split_paths(&std::env::var_os("PATH").unwrap())
            .map(|dir| dir.join("timeout"))
            .find(|path| path.is_file())
            .unwrap();
        let timeout = format!(
            "#!/bin/sh\necho \"timeout $*\" >> \"$LAUNCHER_DIR/chamadas\"\nexec {} \"$@\"\n",
            real_timeout.display()
        );
        let wget = r#"#!/bin/sh
echo "wget $*" >> "$LAUNCHER_DIR/chamadas"
while [ $# -gt 1 ]; do
    case "$1" in -O) out=$2; shift ;; esac
    shift
done
file="$LAUNCHER_DIR/release/${1##*/}"
[ -f "$file" ] || exit 8
cp "$file" "$out"
"#;
        for (name, text) in [("timeout", timeout.as_str()), ("wget", wget)] {
            std::fs::write(bin.join(name), text).unwrap();
            std::fs::set_permissions(bin.join(name), std::fs::Permissions::from_mode(0o755))
                .unwrap();
        }
        self.only_bin = true;
    }

    fn run(&self) -> std::process::Output {
        let path = if self.only_bin {
            self.dir.join("bin").display().to_string()
        } else {
            format!(
                "{}:{}",
                self.dir.join("bin").display(),
                std::env::var("PATH").unwrap()
            )
        };
        let child = {
            let _files = files_lock();
            std::process::Command::new(self.dir.join("plugin/claude-code/server/senior-lsp"))
                .arg("--teste")
                .env("PATH", path)
                .env("LAUNCHER_DIR", &self.dir)
                .env("CLAUDE_PLUGIN_DATA", self.dir.join("data"))
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap()
        };
        child.wait_with_output().unwrap()
    }

    fn calls(&self) -> Vec<String> {
        std::fs::read_to_string(self.dir.join("chamadas"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn data(&self) -> Vec<String> {
        let mut names: Vec<_> = std::fs::read_dir(self.dir.join("data"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }
}

#[cfg(target_os = "linux")]
impl Drop for Launcher {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[cfg(target_os = "linux")]
fn sha256(bytes: &[u8]) -> String {
    let mut child = {
        let _files = files_lock();
        std::process::Command::new("sha256sum")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap()
    };
    std::io::Write::write_all(&mut child.stdin.take().unwrap(), bytes).unwrap();
    let out = child.wait_with_output().unwrap();
    String::from_utf8(out.stdout).unwrap()[..64].to_owned()
}

#[cfg(target_os = "linux")]
#[test]
fn script_do_plugin_baixa_confere_e_reaproveita_o_binario() {
    let version = env!("CARGO_PKG_VERSION");
    let launcher = Launcher::new("instala");
    launcher.release(None);
    let out = launcher.run();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "servidor --teste\n");
    assert_eq!(launcher.data(), [format!("senior-lsp-{version}")]);
    // Os dois pedidos têm limite de tempo, abaixo do startupTimeout do .lsp.json.
    let calls = launcher.calls();
    assert_eq!(calls.len(), 2);
    assert!(
        calls[0].contains("--max-time 40")
            && calls[0].ends_with(&format!("v{version}/senior-lsp-x86_64-unknown-linux-gnu"))
    );
    assert!(calls[1].contains("--max-time 10") && calls[1].ends_with(".sha256"));
    assert!(calls.iter().all(|c| c.contains("--connect-timeout 10")));

    // Na segunda vez usa o binário guardado, sem baixar.
    std::fs::remove_dir_all(launcher.dir.join("release")).unwrap();
    let out = launcher.run();
    assert!(out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stdout), "servidor --teste\n");
    assert_eq!(launcher.calls().len(), 2);
}

#[cfg(target_os = "linux")]
#[test]
fn script_do_plugin_recusa_o_download_errado_sem_deixar_nada() {
    // SHA-256 que não confere.
    let launcher = Launcher::new("sha");
    launcher.release(Some(&"0".repeat(64)));
    let out = launcher.run();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("SHA-256 do download não confere"));
    assert!(out.stdout.is_empty());
    assert!(launcher.data().is_empty());

    // Download que falha, como o que passa do limite de tempo.
    let launcher = Launcher::new("falha");
    let out = launcher.run();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("com limite de 40 segundos"));
    assert!(launcher.data().is_empty());
}

#[cfg(target_os = "linux")]
#[test]
fn script_do_plugin_limita_o_tempo_do_wget() {
    // Sem curl, o wget baixa dentro do timeout, que limita o pedido inteiro.
    let mut launcher = Launcher::new("wget");
    launcher.without_curl();
    launcher.release(None);
    let out = launcher.run();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "servidor --teste\n");
    let calls = launcher.calls();
    assert_eq!(calls.len(), 4, "{calls:?}");
    assert!(calls[0].starts_with("timeout 40 wget "));
    assert!(calls[2].starts_with("timeout 10 wget ") && calls[2].ends_with(".sha256"));
    assert!(
        calls
            .iter()
            .filter(|c| c.starts_with("wget "))
            .all(|c| c.contains("--timeout=10 --tries=1"))
    );
}
