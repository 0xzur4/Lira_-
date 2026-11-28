#!/usr/bin/env python3
"""
Static verification suite for Lirai OS v2.1 Qt6/QML + LayerShellQt HUD (lirai-hud).

Validates without requiring a Linux Qt6 host installation:
  1. Complete file layout & CMakeLists.txt coverage (Qt6, LayerShellQt, KF6WindowSystem, C++20, QML module, install target).
  2. C++20/Qt6/LayerShellQt/KF6 structural checks (brace/paren/bracket balance, zero deprecated Qt6 APIs,
     4-byte BE u32 framing, socket paths, empty QRegion click-through mask, physical pointer Ring 3 guard).
  3. Exact C++ Q_PROPERTY / Q_INVOKABLE / signal / QAbstractListModel role extraction & cross-file validation.
  4. QML lexer validation (brace/paren/bracket balance, string/comment termination, imports, root Window,
     anchor conflict checks, physical release Ring 3 guard).
  5. Exact C++ <-> QML binding alignment across every QML file (ipcClient.*, theme.*, liveStepsModel.*,
     signal handlers, method arities, and model delegate roles).
"""

from __future__ import annotations

import re
import sys
from dataclasses import dataclass, field
from pathlib import Path
from typing import Dict, List, Set, Tuple

HUD_ROOT = Path(__file__).resolve().parent.parent

REQUIRED_QT6_COMPONENTS = [
    "Core",
    "Gui",
    "Qml",
    "Quick",
    "QuickControls2",
    "Network",
    "WaylandClient",
]

REQUIRED_QML_FILES = [
    "qml/DesktopBackdrop.qml",
    "qml/TopStatusBar.qml",
    "qml/FloatingDock.qml",
    "qml/VoiceIntentBar.qml",
    "qml/LiveActionFeed.qml",
    "qml/PermissionDialog.qml",
    "qml/CursorAuraEffect.qml",
]

REQUIRED_CPP_FILES = [
    "src/main.cpp",
    "src/ipc_client.h",
    "src/ipc_client.cpp",
    "src/theme_model.h",
    "src/theme_model.cpp",
]

REQUIRED_IPC_PROPERTIES = {
    "aiEnabled",
    "aiModeState",
    "activeModelName",
    "brainConnected",
    "securityProfile",
    "ramUsageLabel",
    "voiceState",
    "voiceTranscript",
    "audioLevels",
    "currentSessionId",
    "liveStepsModel",
    "cursorAuraActive",
    "cursorX",
    "cursorY",
    "clarificationBox",
    "pendingPermission",
    "sentinelAlert",
    "isLiveIso",
}

REQUIRED_IPC_INVOKABLES = {
    "toggleAiMode": 0,
    "openStudioUi": 1,
    "triggerLastUndo": 0,
    "pauseSession": 0,
    "humanTakeOver": 0,
    "approveRing3WithPhysicalClick": 1,
    "denyRing3": 1,
    "switchSecurityProfile": 1,
    "submitTextIntent": 1,
    "launchDockApp": 1,
    "launchInstaller": 0,
}

REQUIRED_THEME_PROPERTIES = {
    "surface",
    "surfaceAlpha",
    "accent",
    "accentSoft",
    "textPrimary",
    "textSecondary",
    "border",
    "danger",
    "success",
    "blurRadius",
    "cornerRadius",
    "wcagRatio",
}


@dataclass
class ClassMeta:
    name: str
    properties: Dict[str, Dict[str, object]] = field(default_factory=dict)
    invokables: Dict[str, int] = field(default_factory=dict)
    signals: Dict[str, int] = field(default_factory=dict)


class Verifier:
    def __init__(self) -> None:
        self.errors: List[str] = []
        self.checks_passed: int = 0

    def error(self, msg: str) -> None:
        self.errors.append(msg)

    def ok(self) -> None:
        self.checks_passed += 1

    # ------------------------------------------------------------------
    # Comment/string-aware code stripping & delimiter balance checker
    # ------------------------------------------------------------------
    def strip_comments_and_strings(self, text: str, filepath: Path) -> Tuple[str, List[str]]:
        """
        Replaces comments with spaces (preserving newlines) and string contents with spaces
        while checking delimiter balance and unterminated literals.
        """
        out: List[str] = []
        stack: List[Tuple[str, int]] = []
        pairs = {"{": "}", "(": ")", "[": "]"}
        closers = {"}": "{", ")": "(", "]": "["}

        i = 0
        n = len(text)
        line = 1
        in_line_comment = False
        in_block_comment = False
        in_string: str | None = None
        string_start_line = 1
        block_start_line = 1

        while i < n:
            ch = text[i]
            nxt = text[i + 1] if i + 1 < n else ""

            if ch == "\n":
                line += 1
                if in_line_comment:
                    in_line_comment = False
                if in_string is not None:
                    self.error(f"{filepath.relative_to(HUD_ROOT)}:{string_start_line}: unterminated string literal")
                    in_string = None
                out.append("\n")
                i += 1
                continue

            if in_line_comment:
                out.append(" ")
                i += 1
                continue

            if in_block_comment:
                if ch == "*" and nxt == "/":
                    in_block_comment = False
                    out.append("  ")
                    i += 2
                else:
                    out.append(" ")
                    i += 1
                continue

            if in_string is not None:
                if ch == "\\":
                    out.append("  ")
                    i += 2
                    continue
                if ch == in_string:
                    in_string = None
                    out.append(ch)
                else:
                    out.append(" ")
                i += 1
                continue

            # Check start of comments / strings
            if ch == "/" and nxt == "/":
                in_line_comment = True
                out.append("  ")
                i += 2
                continue
            if ch == "/" and nxt == "*":
                in_block_comment = True
                block_start_line = line
                out.append("  ")
                i += 2
                continue
            if ch in ('"', "'"):
                in_string = ch
                string_start_line = line
                out.append(ch)
                i += 1
                continue

            if ch in pairs:
                stack.append((ch, line))
            elif ch in closers:
                if not stack:
                    self.error(f"{filepath.relative_to(HUD_ROOT)}:{line}: unexpected closing '{ch}'")
                else:
                    top_ch, top_line = stack.pop()
                    if top_ch != closers[ch]:
                        self.error(
                            f"{filepath.relative_to(HUD_ROOT)}:{line}: mismatched '{ch}' closing '{top_ch}' opened on line {top_line}"
                        )

            out.append(ch)
            i += 1

        if in_block_comment:
            self.error(f"{filepath.relative_to(HUD_ROOT)}:{block_start_line}: unterminated block comment")
        if in_string is not None:
            self.error(f"{filepath.relative_to(HUD_ROOT)}:{string_start_line}: unterminated string literal")
        for open_ch, open_line in stack:
            self.error(f"{filepath.relative_to(HUD_ROOT)}:{open_line}: unclosed '{open_ch}'")

        stripped = "".join(out)
        return stripped, stripped.splitlines()

    # ------------------------------------------------------------------
    # 1. File presence & CMakeLists.txt validation
    # ------------------------------------------------------------------
    def check_cmake(self) -> None:
        cmake_path = HUD_ROOT / "CMakeLists.txt"
        if not cmake_path.is_file():
            self.error("Missing CMakeLists.txt")
            return

        cmake = cmake_path.read_text(encoding="utf-8")

        for rel in REQUIRED_CPP_FILES + REQUIRED_QML_FILES:
            if not (HUD_ROOT / rel).is_file():
                self.error(f"Missing required file: {rel}")
            else:
                self.ok()

        # Verify every actual source/qml file in src/ and qml/ is registered in CMakeLists.txt
        for src_file in sorted((HUD_ROOT / "src").glob("*")):
            if src_file.suffix in {".cpp", ".h", ".hpp"}:
                rel = src_file.relative_to(HUD_ROOT).as_posix()
                if rel not in cmake:
                    self.error(f"CMakeLists.txt does not list source file: {rel}")
                else:
                    self.ok()

        for qml_file in sorted((HUD_ROOT / "qml").glob("*.qml")):
            rel = qml_file.relative_to(HUD_ROOT).as_posix()
            if rel not in cmake:
                self.error(f"CMakeLists.txt does not list QML file in module/QRC: {rel}")
            else:
                self.ok()

        if "CMAKE_CXX_STANDARD 20" not in cmake:
            self.error("CMakeLists.txt must set CMAKE_CXX_STANDARD 20")
        else:
            self.ok()

        for comp in REQUIRED_QT6_COMPONENTS:
            if not re.search(rf"\b{comp}\b", cmake) or f"Qt6::{comp}" not in cmake:
                self.error(f"CMakeLists.txt missing Qt6 component or link target Qt6::{comp}")
            else:
                self.ok()

        for token in [
            "find_package(LayerShellQt REQUIRED)",
            "LayerShellQt::Interface",
            "find_package(KF6WindowSystem REQUIRED)",
            "KF6::WindowSystem",
            "qt_add_qml_module",
            "install(TARGETS lirai-hud",
            "/usr",
        ]:
            if token not in cmake:
                self.error(f"CMakeLists.txt missing required directive/target: {token}")
            else:
                self.ok()

    # ------------------------------------------------------------------
    # 2. C++ header metadata extraction & source integrity checks
    # ------------------------------------------------------------------
    @staticmethod
    def _count_params(param_str: str) -> int:
        cleaned = param_str.strip()
        if not cleaned or cleaned == "void":
            return 0
        # Split on top-level commas (ignore commas inside template <>)
        depth = 0
        count = 1
        for ch in cleaned:
            if ch in "<(":
                depth += 1
            elif ch in ">)":
                depth = max(0, depth - 1)
            elif ch == "," and depth == 0:
                count += 1
        return count

    def parse_cpp_header(self, header_path: Path) -> Dict[str, ClassMeta]:
        raw = header_path.read_text(encoding="utf-8")
        stripped, _ = self.strip_comments_and_strings(raw, header_path)

        classes: Dict[str, ClassMeta] = {}
        class_iter = list(re.finditer(r"\bclass\s+(\w+)\b[^{;]*\{", stripped))
        for idx, match in enumerate(class_iter):
            cls_name = match.group(1)
            start = match.end()
            # Find matching closing brace for this class body
            depth = 1
            pos = start
            while pos < len(stripped) and depth > 0:
                if stripped[pos] == "{":
                    depth += 1
                elif stripped[pos] == "}":
                    depth -= 1
                pos += 1
            body = stripped[start : pos - 1]
            meta = ClassMeta(name=cls_name)

            # Parse Q_PROPERTY(...)
            for prop_m in re.finditer(r"Q_PROPERTY\s*\(([^)]+)\)", body):
                spec = " ".join(prop_m.group(1).split())
                tokens = spec.split()
                if len(tokens) < 3:
                    self.error(f"{header_path.name}: malformed Q_PROPERTY({spec})")
                    continue
                # Find READ keyword to reliably locate property name (handles pointer types like LiveStepsModel*)
                try:
                    read_idx = tokens.index("READ")
                except ValueError:
                    self.error(f"{header_path.name}: Q_PROPERTY missing READ: {spec}")
                    continue
                prop_name = tokens[read_idx - 1].lstrip("*&")
                writable = "WRITE" in tokens
                notify_sig = tokens[tokens.index("NOTIFY") + 1] if "NOTIFY" in tokens else None
                meta.properties[prop_name] = {
                    "writable": writable,
                    "notify": notify_sig,
                    "constant": "CONSTANT" in tokens,
                }

            # Parse Q_INVOKABLE methods
            for inv_m in re.finditer(r"Q_INVOKABLE\s+[^(;]+?\b(\w+)\s*\(([^)]*)\)", body):
                method_name = inv_m.group(1)
                arity = self._count_params(inv_m.group(2))
                meta.invokables[method_name] = arity

            # Parse signals: section
            sig_section_m = re.search(
                r"\bsignals\s*:(.*?)(?:\b(?:public|protected|private)\b|$)",
                body,
                flags=re.DOTALL,
            )
            if sig_section_m:
                sig_body = sig_section_m.group(1)
                for sig_m in re.finditer(r"\bvoid\s+(\w+)\s*\(([^)]*)\)\s*;", sig_body):
                    meta.signals[sig_m.group(1)] = self._count_params(sig_m.group(2))

            # Validate every NOTIFY signal exists in signals:
            for pname, pinfo in meta.properties.items():
                nsig = pinfo["notify"]
                if nsig is not None and nsig not in meta.signals:
                    self.error(f"{header_path.name}: {cls_name}.{pname} NOTIFY signal '{nsig}' not declared in signals:")
                else:
                    self.ok()

            classes[cls_name] = meta
        return classes

    def check_cpp_sources(self, ipc_meta: ClassMeta, theme_meta: ClassMeta) -> Set[str]:
        # Verify all required IPC properties & invokables
        missing_ipc_props = REQUIRED_IPC_PROPERTIES - set(ipc_meta.properties.keys())
        if missing_ipc_props:
            self.error(f"src/ipc_client.h missing required Q_PROPERTY declarations: {sorted(missing_ipc_props)}")
        else:
            self.ok()

        for inv_name, expected_arity in REQUIRED_IPC_INVOKABLES.items():
            if inv_name not in ipc_meta.invokables:
                self.error(f"src/ipc_client.h missing required Q_INVOKABLE: {inv_name}()")
            elif ipc_meta.invokables[inv_name] != expected_arity:
                self.error(
                    f"src/ipc_client.h Q_INVOKABLE {inv_name} arity mismatch: expected {expected_arity}, got {ipc_meta.invokables[inv_name]}"
                )
            else:
                self.ok()

        missing_theme_props = REQUIRED_THEME_PROPERTIES - set(theme_meta.properties.keys())
        if missing_theme_props:
            self.error(f"src/theme_model.h missing required Q_PROPERTY declarations: {sorted(missing_theme_props)}")
        else:
            self.ok()

        # Validate brace balance and key implementation requirements across all .cpp files
        ipc_cpp = (HUD_ROOT / "src/ipc_client.cpp").read_text(encoding="utf-8")
        theme_cpp = (HUD_ROOT / "src/theme_model.cpp").read_text(encoding="utf-8")
        main_cpp = (HUD_ROOT / "src/main.cpp").read_text(encoding="utf-8")

        for rel in REQUIRED_CPP_FILES:
            p = HUD_ROOT / rel
            self.strip_comments_and_strings(p.read_text(encoding="utf-8"), p)

        # Ensure every Q_INVOKABLE in IpcClient and ThemeModel is defined in its .cpp
        for inv_name in ipc_meta.invokables:
            if f"IpcClient::{inv_name}(" not in ipc_cpp:
                self.error(f"src/ipc_client.cpp missing definition for IpcClient::{inv_name}()")
            else:
                self.ok()

        for inv_name in theme_meta.invokables:
            if f"ThemeModel::{inv_name}(" not in theme_cpp:
                self.error(f"src/theme_model.cpp missing definition for ThemeModel::{inv_name}()")
            else:
                self.ok()

        # Check IPC framing, sockets, lirai-proto HudEvent/PrivilegedRequest tags, and security invariants
        ipc_h = (HUD_ROOT / "src/ipc_client.h").read_text(encoding="utf-8")
        if "8u * 1024u * 1024u" not in ipc_h:
            self.error("src/ipc_client.h SocketChannel::kMaxFrameBytes must be 8 MiB (8u * 1024u * 1024u) matching lirai_proto::MAX_FRAME_SIZE")
        else:
            self.ok()

        for token in [
            "qToBigEndian<quint32>",
            "qFromBigEndian<quint32>",
            "brain.sock",
            "core.sock",
            "voice.sock",
            "/run/lirai-sys/priv.sock",
            "physical_nonce",
            "consumeVerifiedPhysicalClick",
            "privChannel_->isConnected()",
            "issue_physical_nonce",
            "nonce_issued",
            "denied_ring3_nonce_required",
            "LIRAI_AI_ENABLED",
            "lastDismissedAlertId_",
            "ring3_prompt_requested",
            "ring3_prompt_resolved",
            "action_step_updated",
            "theme_updated",
            "cursor_aura_update",
            "visual_clarification_requested",
            "ai_mode_changed",
            "security_profile_changed",
            "ram_telemetry",
            "sentinel_alert",
            "human_yield",
            "session_control",
            "undo_session",
            "sec_lab_switch_mode",
            "sec_lab_state",
            "pure-os-mode",
            "subscribe_human_yield",
            "/run/archiso",
            "calamares",
            "pkexec",
        ]:
            if token not in ipc_cpp:
                self.error(f"src/ipc_client.cpp missing required IPC/proto/security implementation detail: {token}")
            else:
                self.ok()

        # Guard against wrong serde snake_case tags for SecLabSwitchMode / SecLabState
        for bad_tag in ['"seclab_switch_mode"', '"seclab_state"']:
            if bad_tag in ipc_cpp:
                self.error(f"src/ipc_client.cpp uses wrong serde tag {bad_tag} (must be sec_lab_switch_mode / sec_lab_state)")
            else:
                self.ok()

        # Verify dismissSentinelAlert does NOT trigger a get_sentinel_events re-open loop
        dismiss_m = re.search(r"IpcClient::dismissSentinelAlert\([^)]*\)\s*\{", ipc_cpp)
        if not dismiss_m:
            self.error("src/ipc_client.cpp missing IpcClient::dismissSentinelAlert()")
        else:
            depth = 1
            pos = dismiss_m.end()
            while pos < len(ipc_cpp) and depth > 0:
                if ipc_cpp[pos] == "{":
                    depth += 1
                elif ipc_cpp[pos] == "}":
                    depth -= 1
                pos += 1
            dismiss_body = ipc_cpp[dismiss_m.end() : pos - 1]
            if "get_sentinel_events" in dismiss_body or "lastDismissedAlertId_" not in dismiss_body:
                self.error(
                    "src/ipc_client.cpp dismissSentinelAlert() must record lastDismissedAlertId_ and not query get_sentinel_events"
                )
            else:
                self.ok()

        # Check LayerShellQt, KF6WindowSystem, click-through QRegion, physical pointer filter, and all 6 QML URLs in main.cpp
        for token in [
            "LayerShellQt::Shell::useLayerShell()",
            "LayerShellQt::Window::get(",
            "KWindowEffects::enableBlurBehind(",
            "setMask(QRegion())",
            "Qt::WindowTransparentForInput",
            "KeyboardInteractivityExclusive",
            "LayerBackground",
            "LayerTop",
            "LayerOverlay",
            "Anchors(",
            "setExclusiveZone(",
            "pointingDevice()",
            "recordPhysicalPointerPress",
            "recordPhysicalPointerRelease",
        ]:
            if token not in main_cpp:
                self.error(f"src/main.cpp missing required Wayland/KF6/security call: {token}")
            else:
                self.ok()

        # Check no deprecated Qt5/Qt6.0 mouse source() or legacy APIs
        for rel in REQUIRED_CPP_FILES:
            content = (HUD_ROOT / rel).read_text(encoding="utf-8")
            for forbidden in ["->source()", "setNamedColor(", "QRegExp", "qrand("]:
                if forbidden in content:
                    self.error(f"{rel} uses deprecated Qt API forbidden under QT_DISABLE_DEPRECATED_UP_TO=0x060600: {forbidden}")
                else:
                    self.ok()

        # Verify main.cpp loads every QML file via qrc:/LiraiHud/qml/<name>
        for qml_rel in REQUIRED_QML_FILES:
            expected_url = f"qrc:/LiraiHud/{qml_rel}"
            if expected_url not in main_cpp:
                self.error(f"src/main.cpp does not load {expected_url}")
            else:
                self.ok()

        # Extract roleNames() from LiveStepsModel in ipc_client.cpp using brace-depth matching
        roles_m = re.search(r"LiveStepsModel::roleNames\(\)\s*const\s*\{", ipc_cpp)
        role_names: Set[str] = set()
        if not roles_m:
            self.error("src/ipc_client.cpp missing LiveStepsModel::roleNames()")
        else:
            depth = 1
            pos = roles_m.end()
            while pos < len(ipc_cpp) and depth > 0:
                if ipc_cpp[pos] == "{":
                    depth += 1
                elif ipc_cpp[pos] == "}":
                    depth -= 1
                pos += 1
            roles_body = ipc_cpp[roles_m.end() : pos - 1]
            role_names = set(re.findall(r'"(\w+)"', roles_body))
            self.ok()
        return role_names

    # ------------------------------------------------------------------
    # 3. QML syntax, structure & exact C++ binding verification
    # ------------------------------------------------------------------
    def _count_call_args(self, text: str, open_paren_idx: int) -> int:
        depth = 1
        pos = open_paren_idx + 1
        in_str: str | None = None
        arg_tokens = ""
        count = 0
        has_content = False

        while pos < len(text) and depth > 0:
            ch = text[pos]
            if in_str is not None:
                if ch == "\\":
                    pos += 2
                    continue
                if ch == in_str:
                    in_str = None
                has_content = True
                pos += 1
                continue

            if ch in ('"', "'"):
                in_str = ch
                has_content = True
            elif ch in "([{":
                depth += 1
                has_content = True
            elif ch in ")]}":
                depth -= 1
                if depth == 0:
                    if has_content:
                        count += 1
                    break
            elif ch == "," and depth == 1:
                count += 1
                has_content = False
            elif not ch.isspace():
                has_content = True
            pos += 1
        return count

    def check_qml_files(
        self,
        ipc_meta: ClassMeta,
        theme_meta: ClassMeta,
        steps_meta: ClassMeta,
        step_roles: Set[str],
    ) -> None:
        ipc_signal_handlers = {f"on{s[0].upper()}{s[1:]}" for s in ipc_meta.signals}
        ipc_prop_handlers = {f"on{p[0].upper()}{p[1:]}Changed" for p in ipc_meta.properties}
        valid_ipc_handlers = ipc_signal_handlers | ipc_prop_handlers

        for qml_path in sorted((HUD_ROOT / "qml").glob("*.qml")):
            rel = qml_path.relative_to(HUD_ROOT).as_posix()
            raw = qml_path.read_text(encoding="utf-8")
            stripped, lines = self.strip_comments_and_strings(raw, qml_path)

            # Check QtQuick import and root Window { visible: false }
            if "import QtQuick" not in stripped:
                self.error(f"{rel}: missing 'import QtQuick'")
            else:
                self.ok()

            if not re.search(r"\bWindow\s*\{", stripped):
                self.error(f"{rel}: root component must be a QtQuick Window for LayerShellQt")
            else:
                self.ok()

            if not re.search(r"\bvisible\s*:\s*false\b", stripped):
                self.error(f"{rel}: root Window must initialize 'visible: false' so LayerShellQt binds before show()")
            else:
                self.ok()

            # Check for anchor vs direct x/y binding conflicts inside immediate element blocks
            for rect_m in re.finditer(r"\b(?:Rectangle|Item|Text)\s*\{", stripped):
                # Extract shallow property lines of this object (depth == 1)
                depth = 1
                pos = rect_m.end()
                shallow: List[str] = []
                buf: List[str] = []
                while pos < len(stripped) and depth > 0:
                    ch = stripped[pos]
                    if ch == "{":
                        depth += 1
                    elif ch == "}":
                        depth -= 1
                    elif depth == 1:
                        buf.append(ch)
                    pos += 1
                shallow_text = "".join(buf)
                if re.search(r"\banchors\.centerIn\s*:", shallow_text) and re.search(
                    r"(?<![.\w])(?:x|y)\s*:", shallow_text
                ):
                    line_no = stripped[: rect_m.start()].count("\n") + 1
                    self.error(f"{rel}:{line_no}: conflicting 'anchors.centerIn' and direct 'x:'/'y:' binding")

            # Validate every ipcClient.<member> reference
            for m in re.finditer(r"\bipcClient\.(\w+)\b(\s*\()?", stripped):
                member = m.group(1)
                is_call = m.group(2) is not None
                line_no = stripped[: m.start()].count("\n") + 1

                if is_call:
                    if member not in ipc_meta.invokables:
                        self.error(f"{rel}:{line_no}: unknown C++ Q_INVOKABLE 'ipcClient.{member}()'")
                    else:
                        open_idx = stripped.find("(", m.end(1))
                        actual_arity = self._count_call_args(stripped, open_idx)
                        expected_arity = ipc_meta.invokables[member]
                        if actual_arity != expected_arity:
                            self.error(
                                f"{rel}:{line_no}: arity mismatch for 'ipcClient.{member}': expected {expected_arity} arg(s), got {actual_arity}"
                            )
                        else:
                            self.ok()
                else:
                    if member not in ipc_meta.properties:
                        self.error(f"{rel}:{line_no}: unknown C++ Q_PROPERTY 'ipcClient.{member}'")
                    else:
                        # Check if written to via assignment: ipcClient.<member> = ...
                        after = stripped[m.end(1) :]
                        if re.match(r"\s*=(?!=)", after) and not ipc_meta.properties[member]["writable"]:
                            self.error(f"{rel}:{line_no}: attempted write to read-only Q_PROPERTY 'ipcClient.{member}'")
                        else:
                            self.ok()

            # Validate ipcClient.liveStepsModel.<member>
            for m in re.finditer(r"\bipcClient\.liveStepsModel\.(\w+)\b", stripped):
                member = m.group(1)
                line_no = stripped[: m.start()].count("\n") + 1
                if member not in steps_meta.properties and member not in steps_meta.invokables:
                    self.error(f"{rel}:{line_no}: unknown LiveStepsModel member 'liveStepsModel.{member}'")
                else:
                    self.ok()

            # Validate Connections { target: ipcClient ... function onXxx(...) }
            for conn_m in re.finditer(r"\bConnections\s*\{", stripped):
                depth = 1
                pos = conn_m.end()
                while pos < len(stripped) and depth > 0:
                    if stripped[pos] == "{":
                        depth += 1
                    elif stripped[pos] == "}":
                        depth -= 1
                    pos += 1
                conn_body = stripped[conn_m.end() : pos - 1]
                if re.search(r"\btarget\s*:\s*ipcClient\b", conn_body):
                    for fn_m in re.finditer(r"\bfunction\s+(on\w+)\s*\(", conn_body):
                        handler = fn_m.group(1)
                        line_no = stripped[: conn_m.end() + fn_m.start()].count("\n") + 1
                        if handler not in valid_ipc_handlers:
                            self.error(f"{rel}:{line_no}: unknown ipcClient signal handler '{handler}'")
                        else:
                            self.ok()

            # Validate every theme.<member> reference
            for m in re.finditer(r"\btheme\.(\w+)\b(\s*\()?", stripped):
                member = m.group(1)
                is_call = m.group(2) is not None
                line_no = stripped[: m.start()].count("\n") + 1
                if is_call:
                    if member not in theme_meta.invokables:
                        self.error(f"{rel}:{line_no}: unknown C++ Q_INVOKABLE 'theme.{member}()'")
                    else:
                        self.ok()
                else:
                    if member not in theme_meta.properties:
                        self.error(f"{rel}:{line_no}: unknown C++ Q_PROPERTY 'theme.{member}'")
                    else:
                        self.ok()

            # Component-specific semantic verification
            if qml_path.name == "TopStatusBar.qml":
                for expected in ["[Lirai OS]", "[Aktifkan AI]", "Otak:", "[↺ Undo]", "switchSecurityProfile"]:
                    if expected not in raw:
                        self.error(f"{rel}: missing required UI element/binding '{expected}'")
                    else:
                        self.ok()

            elif qml_path.name == "DesktopBackdrop.qml":
                for expected in ["Lirai OS v2.1", "theme.surface", "theme.accent", "Gradient"]:
                    if expected not in raw:
                        self.error(f"{rel}: missing required DesktopBackdrop element '{expected}'")
                    else:
                        self.ok()
                if "ShaderEffect" in raw:
                    self.error(f"{rel}: must not use heavy ShaderEffect (keep software rendering smooth in VirtualBox)")
                else:
                    self.ok()

            elif qml_path.name == "FloatingDock.qml":
                for app_id in ['"files"', '"browser"', '"apphub"', '"seclab"', '"studio"', "Install OS", "isLiveIso", "launchInstaller"]:
                    if app_id not in raw:
                        self.error(f"{rel}: missing required dock item/binding {app_id}")
                    else:
                        self.ok()

            elif qml_path.name == "VoiceIntentBar.qml":
                for expected in ["Barge-In", "Tier 3:", "Super+Space", "submitTextIntent", "audioLevels"]:
                    if expected not in raw:
                        self.error(f"{rel}: missing required VoiceIntentBar element '{expected}'")
                    else:
                        self.ok()

            elif qml_path.name == "LiveActionFeed.qml":
                for expected in ["LIVE ACTION FEED", "Pause", "Ambil Alih", "Undo", "humanTakeOver", "pauseSession"]:
                    if expected not in raw:
                        self.error(f"{rel}: missing required LiveActionFeed element '{expected}'")
                    else:
                        self.ok()
                # Validate delegate required properties against LiveStepsModel::roleNames()
                for req_m in re.finditer(r"\brequired\s+property\s+\w+\s+(\w+)\b", stripped):
                    role = req_m.group(1)
                    if role not in step_roles:
                        line_no = stripped[: req_m.start()].count("\n") + 1
                        self.error(f"{rel}:{line_no}: delegate required property '{role}' not in LiveStepsModel::roleNames()")
                    else:
                        self.ok()

            elif qml_path.name == "PermissionDialog.qml":
                for expected in ["approveRing3WithPhysicalClick", "denyRing3", "sentinelAlert", "isTainted", "remainingSeconds"]:
                    if expected not in raw:
                        self.error(f"{rel}: missing required PermissionDialog element '{expected}'")
                    else:
                        self.ok()
                # Verify approveRing3WithPhysicalClick is called inside onReleased (anti-automation physical click)
                if not re.search(r"onReleased\s*:[\s\S]{0,400}approveRing3WithPhysicalClick", raw):
                    self.error(f"{rel}: approveRing3WithPhysicalClick must be triggered inside pointer onReleased handler")
                else:
                    self.ok()

            elif qml_path.name == "CursorAuraEffect.qml":
                for expected in ["cursorAuraActive", "cursorX", "cursorY", "clarificationBox", "65%"]:
                    if expected not in raw:
                        self.error(f"{rel}: missing required CursorAuraEffect element '{expected}'")
                    else:
                        self.ok()

    def run(self) -> int:
        print(f"[verify_hud] Auditing Lirai OS HUD at: {HUD_ROOT}")
        self.check_cmake()

        ipc_classes = self.parse_cpp_header(HUD_ROOT / "src/ipc_client.h")
        theme_classes = self.parse_cpp_header(HUD_ROOT / "src/theme_model.h")

        ipc_meta = ipc_classes.get("IpcClient")
        steps_meta = ipc_classes.get("LiveStepsModel")
        theme_meta = theme_classes.get("ThemeModel")

        if not ipc_meta or not steps_meta or not theme_meta:
            self.error("Failed to parse required C++ classes (IpcClient, LiveStepsModel, ThemeModel)")
        else:
            step_roles = self.check_cpp_sources(ipc_meta, theme_meta)
            self.check_qml_files(ipc_meta, theme_meta, steps_meta, step_roles)

            print(
                f"[verify_hud] Extracted C++ bindings: "
                f"IpcClient({len(ipc_meta.properties)} props, {len(ipc_meta.invokables)} invokables, {len(ipc_meta.signals)} signals), "
                f"ThemeModel({len(theme_meta.properties)} props, {len(theme_meta.invokables)} invokables), "
                f"LiveStepsModel({len(step_roles)} roles)"
            )

        if self.errors:
            print(f"[verify_hud] FAILED with {len(self.errors)} error(s):")
            for err in self.errors:
                print(f"  - ERROR: {err}")
            return 1

        print(f"[verify_hud] PASSED: {self.checks_passed} checks verified, 0 errors.")
        return 0


if __name__ == "__main__":
    sys.exit(Verifier().run())
