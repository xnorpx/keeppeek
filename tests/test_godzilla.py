from __future__ import annotations

import io
import subprocess
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path
from typing import Any
from unittest.mock import patch

import godzilla


def _make_metadata(
    packages: list[tuple[str, str]],
    workspace_ids: list[str],
    edges: dict[str, list[tuple[str, list[str | None]]]],
    manifest_paths: dict[str, str] | None = None,
) -> dict[str, Any]:
    return {
        "packages": [
            {
                "id": pkg_id,
                "name": name,
                "manifest_path": (manifest_paths or {}).get(pkg_id, f"/repo/{name}/Cargo.toml"),
            }
            for pkg_id, name in packages
        ],
        "workspace_members": workspace_ids,
        "resolve": {
            "nodes": [
                {
                    "id": pkg_id,
                    "deps": [
                        {
                            "pkg": dep_id,
                            "dep_kinds": [{"kind": kind} for kind in kinds],
                        }
                        for dep_id, kinds in edges.get(pkg_id, [])
                    ],
                }
                for pkg_id, _ in packages
            ]
        },
    }


class StripRustCommentsAndLiteralsTests(unittest.TestCase):
    def test_strips_comments_and_preserves_line_numbers(self) -> None:
        source = (
            "// tokio::main async fn fake()\n"
            "/* outer /* nested async fn */ tokio::spawn */\n"
            "fn real() {}\n"
        )
        stripped = godzilla.strip_rust_comments_and_literals(source)
        assert stripped.count("\n") == source.count("\n")
        assert "tokio" not in stripped
        assert "async" not in stripped
        assert "fn real() {}" in stripped

    def test_strips_strings_raw_strings_and_char_literals_without_breaking_lifetimes(
        self,
    ) -> None:
        source = (
            'const A: &str = "async fn tokio::main \\"quoted\\"";\n'
            'const B: &[u8] = b"futures::executor";\n'
            'const C: &core::ffi::CStr = c"smol::block_on";\n'
            'const D: &str = r##"async { x.await }"##;\n'
            "const E: char = '\"';\n"
            "const F: char = '\\'';\n"
            "const G: char = '\\u{0_0_0_0_2_2}';\n"
            "fn borrow<'a>(input: &'a str) -> impl core::fmt::Display + use<'a> {\n"
            "    let r#async = input;\n"
            "    r#async\n"
            "}\n"
            "async fn caught() {}\n"
        )
        stripped = godzilla.strip_rust_comments_and_literals(source)
        assert stripped.count("\n") == source.count("\n")
        assert "tokio" not in stripped
        assert "futures" not in stripped
        assert "smol" not in stripped
        assert "r#async" in stripped
        assert "async fn caught()" in stripped


class ManifestPolicyTests(unittest.TestCase):
    def test_rejects_banned_dependencies_across_sections_and_renames(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "Cargo.toml").write_text(
                """
[workspace.dependencies]
my_rt = { package = "tokio", version = "1" }

[dependencies]
async_std = "1"
rumqttc = "0.24"

[dev-dependencies]
futures_util = "0.3"

[build-dependencies]
hyper-util = "0.1"

[target.'cfg(windows)'.dependencies]
smol = "2"

[patch.crates-io]
sneaky = { package = "tokio-util", path = "crates/sneaky" }
""",
                encoding="utf-8",
            )
            violations = godzilla.check_manifests(root)
            messages = [v.message for v in violations]
            assert len(violations) == 7, messages
            for expected in (
                "tokio",
                "async-std",
                "rumqttc",
                "futures-util",
                "hyper-util",
                "smol",
                "tokio-util",
            ):
                assert any(expected in msg for msg in messages), (expected, messages)

    def test_reports_invalid_toml_manifest_parse_error(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "Cargo.toml").write_text("[dependencies\nbroken =", encoding="utf-8")
            violations = godzilla.check_manifests(root)
            assert len(violations) == 1
            assert violations[0].rule == "manifest-parse"
            assert violations[0].location == "Cargo.toml"

    def test_pollster_allowed_only_in_turso_manifests(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "Cargo.toml").write_text(
                '[dependencies]\npollster = "1.0"\n',
                encoding="utf-8",
            )
            extra_dir = root / "crates" / "camera"
            extra_dir.mkdir(parents=True)
            (extra_dir / "Cargo.toml").write_text(
                '[dependencies]\npollster = "1.0"\n',
                encoding="utf-8",
            )
            violations = godzilla.check_manifests(root)
            assert len(violations) == 1
            assert violations[0].location == "crates/camera/Cargo.toml"
            assert "pollster" in violations[0].message

    def test_allows_clean_sync_manifest(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "Cargo.toml").write_text(
                """
[package]
name = "keeppeek"
version = "0.1.0"

[dependencies]
mqtt-protocol-core = "0.7.9"
native-tls = "0.2.18"
polling = "3.11.0"
ureq = "3.5.2"
""",
                encoding="utf-8",
            )
            assert godzilla.check_manifests(root) == []

    def test_rejects_ffmpeg_and_libav_dependencies_across_sections_and_renames(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "Cargo.toml").write_text(
                """
[workspace.dependencies]
media_wrap = { package = "ffmpeg-sidecar", version = "2" }

[dependencies]
ffmpeg = "0.3"
ffmpeg_next = "7"
ac-ffmpeg = "0.19"
rsmpeg = "0.16"

[dev-dependencies]
ez_ffmpeg = "0.5"
ffprobe = "0.4"

[build-dependencies]
ffmpeg-sys-next = "7"

[target.'cfg(unix)'.dependencies]
libavcodec-sys = "0.1"

[patch.crates-io]
sneaky = { package = "rusty_ffmpeg", path = "crates/sneaky" }
""",
                encoding="utf-8",
            )
            violations = godzilla.check_manifests(root)
            messages = [v.message for v in violations]
            assert len(violations) == 10, messages
            for expected in (
                "ffmpeg-sidecar",
                "ffmpeg",
                "ffmpeg-next",
                "ac-ffmpeg",
                "rsmpeg",
                "ez-ffmpeg",
                "ffprobe",
                "ffmpeg-sys-next",
                "libavcodec-sys",
                "rusty-ffmpeg",
            ):
                assert any(f"'{expected}'" in msg for msg in messages), (expected, messages)


class CargoMetadataPolicyTests(unittest.TestCase):
    def test_catches_transitive_tokio_through_normal_and_root_dev_deps(self) -> None:
        metadata = _make_metadata(
            packages=[
                ("kp", "keeppeek"),
                ("mq", "rumqttc"),
                ("tk", "tokio"),
                ("fu", "futures-util"),
            ],
            workspace_ids=["kp"],
            edges={
                "kp": [("mq", [None]), ("fu", ["dev"])],
                "mq": [("tk", [None])],
            },
        )
        violations = godzilla.check_metadata_document(metadata, "x86_64-unknown-linux-gnu")
        messages = [v.message for v in violations]
        assert any("keeppeek -> rumqttc" in m for m in messages), messages
        assert any("keeppeek -> futures-util" in m for m in messages), messages

    def test_catches_transitive_ffmpeg_dependencies(self) -> None:
        metadata = _make_metadata(
            packages=[
                ("kp", "keeppeek"),
                ("vh", "video-helper"),
                ("fs", "ffmpeg-sys-next"),
                ("mt", "media-tools"),
                ("rs", "rsmpeg"),
            ],
            workspace_ids=["kp"],
            edges={
                "kp": [("vh", [None]), ("mt", ["dev"])],
                "vh": [("fs", [None])],
                "mt": [("rs", [None])],
            },
        )
        violations = godzilla.check_metadata_document(metadata, "aarch64-apple-darwin")
        messages = [v.message for v in violations]
        assert len(violations) == 2, messages
        assert any("keeppeek -> video-helper -> ffmpeg-sys-next" in m for m in messages), messages
        assert any("keeppeek -> media-tools -> rsmpeg" in m for m in messages), messages

    def test_normal_dep_is_not_mislabeled_when_shorter_dev_path_shares_node(self) -> None:
        metadata = _make_metadata(
            packages=[
                ("kp", "keeppeek"),
                ("mid", "middle"),
                ("shared", "shared"),
                ("tk", "tokio"),
            ],
            workspace_ids=["kp"],
            edges={
                "kp": [("shared", ["dev"]), ("mid", [None])],
                "mid": [("shared", [None])],
                "shared": [("tk", [None])],
            },
        )
        violations = godzilla.check_metadata_document(metadata, "x86_64-unknown-linux-gnu")
        assert len(violations) == 1, violations
        assert "(normal/build): keeppeek -> middle -> shared -> tokio" in violations[0].message

    def test_ignores_transitive_dev_deps_and_enforces_narrow_edge_allowlist(self) -> None:
        metadata = _make_metadata(
            packages=[
                ("kp", "keeppeek"),
                ("tc", "test-camera"),
                ("ro", "rouille"),
                ("pg", "postgres"),
                ("tk", "tokio"),
                ("kd", "keeppeek-desktop"),
                ("ta", "tauri"),
                ("pl", "pollster"),
            ],
            workspace_ids=["kp", "tc", "ro", "kd"],
            edges={
                "kp": [("ro", [None]), ("pl", [None])],
                "tc": [("kp", [None])],
                "ro": [("pg", ["dev"])],
                "pg": [("tk", [None])],
                "kd": [("ta", [None])],
                "ta": [("tk", [None])],
            },
        )
        assert godzilla.check_metadata_document(metadata, "x86_64-pc-windows-msvc") == []

    def test_rejects_bypass_outside_allowed_edges(self) -> None:
        metadata = _make_metadata(
            packages=[
                ("kd", "keeppeek-desktop"),
                ("ta", "tauri"),
                ("rq", "reqwest"),
                ("tk", "tokio"),
                ("ro", "rouille"),
                ("pg", "postgres"),
                ("sv", "keeppeek-supervisor"),
                ("pl", "pollster"),
            ],
            workspace_ids=["kd", "ro", "sv"],
            edges={
                # Reject direct reqwest from keeppeek-desktop even though tauri is allowed.
                "kd": [("ta", [None]), ("rq", [None])],
                "ta": [("tk", [None])],
                "rq": [("tk", [None])],
                # Reject promoting rouille -> postgres from dev to normal.
                "ro": [("pg", [None])],
                "pg": [("tk", [None])],
                # Reject adding pollster to keeppeek-supervisor.
                "sv": [("pl", [None])],
            },
        )
        violations = godzilla.check_metadata_document(metadata, "x86_64-pc-windows-msvc")
        messages = [v.message for v in violations]
        assert len(violations) == 3, messages
        assert any("keeppeek-desktop -> reqwest" in m for m in messages), messages
        assert any("rouille -> postgres -> tokio" in m for m in messages), messages
        assert any("keeppeek-supervisor -> pollster" in m for m in messages), messages

    def test_flags_untracked_standalone_manifest_and_uses_utf8_subprocess_decoding(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            root_manifest = root / "Cargo.toml"
            root_manifest.write_text('[package]\nname = "root"\nversion = "0.1.0"\n', "utf-8")
            standalone_dir = root / "tools" / "sneaky"
            standalone_dir.mkdir(parents=True)
            (standalone_dir / "Cargo.toml").write_text(
                '[package]\nname = "sneaky"\nversion = "0.1.0"\n',
                encoding="utf-8",
            )
            fake_json = (
                '{"packages":[{"id":"r","name":"root","manifest_path":"'
                + str(root_manifest).replace("\\", "\\\\")
                + '"}],"workspace_members":["r"],"resolve":{"nodes":[{"id":"r","deps":[]}]}}'
            )

            def fake_run(*_args: Any, **kwargs: Any) -> subprocess.CompletedProcess[str]:
                assert kwargs.get("encoding") == "utf-8"
                assert kwargs.get("errors") == "replace"
                return subprocess.CompletedProcess([], 0, stdout=fake_json, stderr="")

            with patch("godzilla.subprocess.run", side_effect=fake_run):
                violations = godzilla.check_cargo_metadata(
                    root,
                    platforms=("x86_64-unknown-linux-gnu",),
                    standalone_unlocked_manifests=frozenset(),
                )
            assert len(violations) == 1, violations
            assert violations[0].rule == "untracked-manifest"
            assert violations[0].location == "tools/sneaky/Cargo.toml"

    def test_reports_cargo_metadata_subprocess_and_json_errors(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "Cargo.toml").write_text("", encoding="utf-8")
            failed = subprocess.CompletedProcess([], 101, stdout="", stderr="lockfile out of date")
            with patch("godzilla.subprocess.run", return_value=failed):
                violations = godzilla.check_cargo_metadata(
                    root,
                    platforms=("x86_64-unknown-linux-gnu",),
                    standalone_unlocked_manifests=frozenset(),
                )
            assert len(violations) == 1
            assert violations[0].rule == "cargo-metadata-error"
            assert "lockfile out of date" in violations[0].message

            bad_json = subprocess.CompletedProcess([], 0, stdout="{not-json", stderr="")
            with patch("godzilla.subprocess.run", return_value=bad_json):
                violations = godzilla.check_cargo_metadata(
                    root,
                    platforms=("x86_64-unknown-linux-gnu",),
                    standalone_unlocked_manifests=frozenset(),
                )
            assert len(violations) == 1
            assert violations[0].rule == "cargo-metadata-error"
            assert "invalid cargo metadata JSON" in violations[0].message


class RustSourcePolicyTests(unittest.TestCase):
    def test_candidate_regex_matches_every_banned_crate_identifier(self) -> None:
        for crate in godzilla.BANNED_CRATE_EXACT:
            ident = crate.replace("-", "_")
            assert godzilla._CANDIDATE_RE.search(f"{ident}::foo") is not None, ident
        for prefix in godzilla.BANNED_CRATE_PREFIXES:
            ident = f"{prefix.replace('-', '_')}sample"
            assert godzilla._CANDIDATE_RE.search(f"{ident}::foo") is not None, ident
        for sub in godzilla.BANNED_CRATE_SUBSTRINGS:
            base = sub.replace("-", "_")
            for ident in (base, f"{base}_next", f"rusty_{base}"):
                assert godzilla._CANDIDATE_RE.search(f"{ident}::foo") is not None, ident

    def test_rejects_ffmpeg_crate_imports_while_allowing_cli_literals_and_fields(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "src").mkdir()
            (root / "src" / "media.rs").write_text(
                "struct Config { ffmpeg_binary: String }\n"
                'fn probe() { let _ = std::process::Command::new("ffmpeg"); }\n'
                "// ffmpeg_next::init() in a comment is allowed.\n"
                "use ffmpeg_next::format;\n"
                "use ac_ffmpeg::codec;\n"
                "use rsmpeg::avcodec;\n"
                "use libavcodec_sys::AVCodec;\n"
                "extern crate rusty_ffmpeg;\n"
                'fn run() { let _ = ::ffprobe::ffprobe("clip.mp4"); }\n',
                encoding="utf-8",
            )
            violations = godzilla.check_rust_sources(
                root,
                turso_async_files=frozenset(),
                tauri_async_files=frozenset(),
            )
            assert [(v.rule, v.location) for v in violations] == [
                ("forbidden-runtime", "src/media.rs:4"),
                ("forbidden-runtime", "src/media.rs:5"),
                ("forbidden-runtime", "src/media.rs:6"),
                ("forbidden-runtime", "src/media.rs:7"),
                ("forbidden-runtime", "src/media.rs:8"),
                ("forbidden-runtime", "src/media.rs:9"),
            ], violations

    def test_rejects_async_runtime_leading_colons_braced_uses_and_task_items(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            src = root / "src"
            src.mkdir()
            (src / "bad.rs").write_text(
                "fn ok<'a>(x: &'a str) -> impl core::fmt::Display + use<'a> {\n"
                "    let r#async = x;\n"
                '    let _ = "async fn tokio::main";\n'
                "    // foo().await\n"
                "    r#async\n"
                "}\n"
                "use std::{future::Future, task::{Context, Poll}};\n"
                "use core::{future, task::Waker};\n"
                "use alloc::task::Wake;\n"
                "use std::task::*;\n"
                "use tauri::{Manager, async_runtime};\n"
                "use {::tokio::runtime::Runtime};\n"
                "#[::tokio::main]\n"
                "#[::async_trait::async_trait]\n"
                "async\n"
                "fn sneaky_async() {\n"
                "    let _ = ::tokio::runtime::Builder::new_current_thread();\n"
                "    let _ = ::futures::executor::block_on(async move {\n"
                "        work()\n"
                "            .await\n"
                "    });\n"
                "    let _ = async || 1;\n"
                "    let _ = std::task::ready!(p);\n"
                "    let _ = pollster::block_on(x);\n"
                "    let _ = deadpool::managed::Pool::builder();\n"
                "}\n",
                encoding="utf-8",
            )
            violations = godzilla.check_rust_sources(
                root,
                turso_async_files=frozenset(),
                tauri_async_files=frozenset(),
            )
            rules_and_lines = {(v.rule, v.location) for v in violations}
            expected = {
                ("async-syntax", "src/bad.rs:7"),
                ("async-syntax", "src/bad.rs:8"),
                ("async-syntax", "src/bad.rs:9"),
                ("async-syntax", "src/bad.rs:10"),
                ("tauri-async-runtime", "src/bad.rs:11"),
                ("forbidden-runtime", "src/bad.rs:12"),
                ("forbidden-runtime", "src/bad.rs:13"),
                ("forbidden-runtime", "src/bad.rs:14"),
                ("async-syntax", "src/bad.rs:15"),
                ("forbidden-runtime", "src/bad.rs:17"),
                ("forbidden-runtime", "src/bad.rs:18"),
                ("async-syntax", "src/bad.rs:18"),
                ("async-syntax", "src/bad.rs:20"),
                ("async-syntax", "src/bad.rs:22"),
                ("async-syntax", "src/bad.rs:23"),
                ("async-syntax", "src/bad.rs:24"),
                ("forbidden-runtime", "src/bad.rs:25"),
            }
            for item in expected:
                assert item in rules_and_lines, (item, sorted(rules_and_lines))
            # Ensure use<'a>, r#async, strings, and comments do not trigger violations.
            assert not any(
                v.location.endswith((":1", ":2", ":3", ":4", ":5")) for v in violations
            ), violations

    def test_rejects_raw_identifier_aliases_and_arrow_leading_colon_paths(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "src").mkdir()
            (root / "src" / "tricky.rs").write_text(
                "use tokio as r#match;\n"
                "use std::{future as r#type};\n"
                "use tauri::{Manager, async_runtime as r#loop};\n"
                "fn a() ->::tokio::runtime::Runtime { todo!() }\n"
                "fn b() ->::std::future::Ready<()> { todo!() }\n"
                "fn c(x: u8) { match x { 0=>::tokio::spawn(x), _ => () } }\n"
                "fn d() { let _ = ::r#tokio::runtime::Handle::current(); }\n",
                encoding="utf-8",
            )
            violations = godzilla.check_rust_sources(
                root,
                turso_async_files=frozenset(),
                tauri_async_files=frozenset(),
            )
            rules_and_lines = {(v.rule, v.location) for v in violations}
            expected = {
                ("forbidden-runtime", "src/tricky.rs:1"),
                ("async-syntax", "src/tricky.rs:2"),
                ("tauri-async-runtime", "src/tricky.rs:3"),
                ("forbidden-runtime", "src/tricky.rs:4"),
                ("async-syntax", "src/tricky.rs:5"),
                ("forbidden-runtime", "src/tricky.rs:6"),
                ("forbidden-runtime", "src/tricky.rs:7"),
            }
            for item in expected:
                assert item in rules_and_lines, (item, sorted(rules_and_lines))

    def test_deadpool_only_file_is_not_skipped_by_candidate_prefilter(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "src").mkdir()
            (root / "src" / "pool.rs").write_text(
                "fn make() { let _ = deadpool::Runtime::Tokio1; }\n",
                encoding="utf-8",
            )
            violations = godzilla.check_rust_sources(
                root,
                turso_async_files=frozenset(),
                tauri_async_files=frozenset(),
            )
            assert [(v.rule, v.location) for v in violations] == [
                ("forbidden-runtime", "src/pool.rs:1")
            ]

    def test_enforces_turso_and_tauri_boundaries_and_ratchets_stale_entries(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "src").mkdir()
            (root / "src" / "turso_ok.rs").write_text(
                "fn db() { pollster::block_on(async { query().await }); }\n",
                encoding="utf-8",
            )
            (root / "src" / "turso_bad_runtime.rs").write_text(
                "fn db() { tokio::spawn(async {}); }\n",
                encoding="utf-8",
            )
            (root / "src" / "turso_bad_tauri.rs").write_text(
                "use tauri::{Manager, async_runtime};\n"
                "fn db() { async_runtime::spawn(async {}); }\n",
                encoding="utf-8",
            )
            (root / "src" / "desktop_ok.rs").write_text(
                "async fn cmd() { tauri::async_runtime::spawn_blocking(|| ()).await; }\n",
                encoding="utf-8",
            )
            (root / "src" / "stale_now_sync.rs").write_text(
                "fn pure_sync() -> i32 { 42 }\n",
                encoding="utf-8",
            )
            violations = godzilla.check_rust_sources(
                root,
                turso_async_files=frozenset(
                    {
                        "src/turso_ok.rs",
                        "src/turso_bad_runtime.rs",
                        "src/turso_bad_tauri.rs",
                        "src/stale_now_sync.rs",
                        "src/deleted_file.rs",
                    }
                ),
                tauri_async_files=frozenset({"src/desktop_ok.rs"}),
            )
            by_loc = {(v.rule, v.location) for v in violations}
            assert ("forbidden-runtime", "src/turso_bad_runtime.rs:1") in by_loc
            assert ("tauri-async-runtime", "src/turso_bad_tauri.rs:1") in by_loc
            assert ("stale-allowlist", "src/stale_now_sync.rs") in by_loc
            assert ("stale-allowlist", "src/deleted_file.rs") in by_loc
            assert not any(
                v.location.startswith(("src/turso_ok.rs", "src/desktop_ok.rs")) for v in violations
            ), violations


class CliAndLiveRepositoryGateTests(unittest.TestCase):
    def test_main_returns_nonzero_when_violations_exist(self) -> None:
        sample = [godzilla.Violation("async-syntax", "src/app.rs:10", "forbidden")]
        stderr_buffer = io.StringIO()
        with (
            patch.object(godzilla, "check_repository", return_value=sample),
            redirect_stderr(stderr_buffer),
        ):
            code = godzilla.main(["--repo-root", "."])
        assert code == 1
        assert "Godzilla: FAILED" in stderr_buffer.getvalue()
        assert "src/app.rs:10" in stderr_buffer.getvalue()

    def test_main_returns_zero_when_clean(self) -> None:
        stdout_buffer = io.StringIO()
        with (
            patch.object(godzilla, "check_repository", return_value=[]),
            redirect_stdout(stdout_buffer),
        ):
            code = godzilla.main(["--repo-root", "."])
        assert code == 0
        assert "Godzilla: OK" in stdout_buffer.getvalue()

    def test_current_repository_passes_godzilla(self) -> None:
        repo_root = Path(__file__).resolve().parent.parent
        violations = godzilla.check_repository(repo_root)
        assert violations == [], violations

    def test_multi_platform_metadata_preserves_deterministic_order_and_aggregates(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            root_manifest = root / "Cargo.toml"
            root_manifest.write_text("[package]\nname = 'app'\n", encoding="utf-8")

            def fake_run(_repo: Path, _manifest: Path, target_platform: str):
                if target_platform == "plat-a":
                    return (
                        _make_metadata(
                            [("app", "app"), ("tokio", "tokio")],
                            ["app"],
                            {"app": [("tokio", [None])]},
                            {"app": str(root_manifest), "tokio": "/cargo/tokio/Cargo.toml"},
                        ),
                        None,
                    )
                if target_platform == "plat-b":
                    return (
                        _make_metadata(
                            [("app", "app"), ("smol", "smol")],
                            ["app"],
                            {"app": [("smol", [None])]},
                            {"app": str(root_manifest), "smol": "/cargo/smol/Cargo.toml"},
                        ),
                        None,
                    )
                return None, godzilla.Violation("cargo-metadata-error", target_platform, "boom")

            with patch.object(godzilla, "_run_cargo_metadata", side_effect=fake_run):
                violations = godzilla.check_cargo_metadata(
                    root,
                    platforms=("plat-b", "plat-a", "plat-err"),
                    standalone_unlocked_manifests=frozenset(),
                )
            assert [(v.rule, v.location) for v in violations] == sorted(
                [
                    ("banned-cargo-dep", "plat-a:app"),
                    ("banned-cargo-dep", "plat-b:app"),
                    ("cargo-metadata-error", "plat-err"),
                ]
            ), violations


if __name__ == "__main__":
    unittest.main()
