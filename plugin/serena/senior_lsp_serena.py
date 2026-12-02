"""Expõe o servidor das regras do ERP Senior ao Serena."""

import os
import shutil
from pathlib import Path

from solidlsp import SolidLanguageServer
from solidlsp.ls_config import ExternalLanguageServerId, FilenameMatcher, LanguageServerRegistry
from solidlsp.lsp_protocol_handler.server import ProcessLaunchInfo


class SeniorFilenameMatcher(FilenameMatcher):
    def is_relevant_filename(self, fn: str) -> bool:
        parts = fn.replace("\\", "/").lower().split("/")
        name = parts[-1]
        if name == "rule.txt":
            return True
        if "modelos" not in parts[:-1]:
            return False
        return name.endswith(".json") or (parts[-2] == "regras" and name.endswith(".txt"))


class SeniorLanguageServer(SolidLanguageServer):
    def __init__(self, config, repository_root_path, solidlsp_settings):
        super().__init__(config, repository_root_path, None, "lsp-senior", solidlsp_settings)

    def _create_process_launch_info(self) -> ProcessLaunchInfo:
        configured_path = os.environ.get("SENIOR_LSP_BIN")
        command = str(Path(configured_path).expanduser()) if configured_path else "senior-lsp"
        executable = shutil.which(command)
        if executable is None:
            raise FileNotFoundError("Instale senior-lsp no PATH ou indique o executável em SENIOR_LSP_BIN.")
        return ProcessLaunchInfo(cmd=[str(Path(executable).absolute())], cwd=self.repository_root_path)

    def _create_base_initialize_params(self) -> dict:
        return {
            "capabilities": {
                "textDocument": {
                    "documentSymbol": {"hierarchicalDocumentSymbolSupport": True},
                },
            },
        }

    def _start_server(self) -> None:
        # O observador do SolidLSP já armazena os diagnósticos publicados.
        self.server.on_notification("textDocument/publishDiagnostics", lambda _: None)
        self.server.start()
        self.server.send.initialize(self._create_initialize_params())
        self.server.notify.initialized({})

    def _get_language_id_for_file(self, relative_file_path: str) -> str:
        return "json" if relative_file_path.lower().endswith(".json") else self.language_id


def register() -> None:
    LanguageServerRegistry.get_instance().register(
        ExternalLanguageServerId(
            key="senior",
            matcher=SeniorFilenameMatcher("Rule.txt", ".json", ".txt", case_sensitive=False),
            implementation=SeniorLanguageServer,
        )
    )
