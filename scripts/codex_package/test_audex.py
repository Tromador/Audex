"""Audex reuses the canonical package with a real entry point and offline inputs."""

import json
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from codex_package import audex_v8, cargo, cli
from codex_package.targets import PACKAGE_VARIANTS, TARGET_SPECS

GNU = TARGET_SPECS["x86_64-unknown-linux-gnu"]


def build(root: Path, variant: str, code_mode_host_bin: Path | None = None):
    return cargo.build_source_binaries(
        GNU,
        PACKAGE_VARIANTS[variant],
        cargo="cargo",
        profile="dev",
        entrypoint_bin=None,
        code_mode_host_bin=code_mode_host_bin,
        exec_server_bin=None,
        bwrap_bin=None,
        codex_command_runner_bin=None,
        codex_windows_sandbox_setup_bin=None,
    )


def output_dir(temp: str) -> Path:
    root = Path(temp)
    for name in ["audex", "codex", "codex-code-mode-host", "codex-exec-server", "bwrap"]:
        (root / name).write_bytes(b"fixture")
    return root


class AudexPackageTest(unittest.TestCase):
    def test_real_regular_entrypoint_and_complete_companions(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            source = root / "executable"
            source.write_bytes(b"local executable fixture")
            source.chmod(0o755)
            package = root / "package"
            args = cli.create_parser().parse_args(
                [
                    "--variant",
                    "audex",
                    "--target",
                    "x86_64-unknown-linux-gnu",
                    "--package-dir",
                    str(package),
                    "--entrypoint-bin",
                    str(source),
                    "--code-mode-host-bin",
                    str(source),
                    "--exec-server-bin",
                    str(source),
                    "--bwrap-bin",
                    str(source),
                    "--rg-bin",
                    str(source),
                    "--strip",
                    "none",
                ]
            )
            with (
                patch.object(
                    audex_v8, "download_file", side_effect=AssertionError("network")
                ),
                patch.object(
                    cargo, "cargo_v8_env", side_effect=AssertionError("V8 setup")
                ),
            ):
                cli.assemble_package(args)
            metadata = json.loads((package / "codex-package.json").read_text())
            self.assertEqual(metadata["entrypoint"], "bin/audex")
            self.assertEqual(metadata["variant"], "audex")
            for name in [
                "bin/audex",
                "bin/codex-code-mode-host",
                "bin/codex-exec-server",
                "codex-resources/bwrap",
                "codex-path/rg",
            ]:
                self.assertTrue((package / name).is_file())
                self.assertFalse((package / name).is_symlink())
                self.assertEqual((package / name).read_bytes(), source.read_bytes())

    def test_missing_ripgrep_is_refused_without_download(self):
        args = cli.create_parser().parse_args(["--variant", "audex"])
        with self.assertRaisesRegex(RuntimeError, "explicit local --rg-bin"):
            cli.assemble_package(args)

    def test_missing_v8_inputs_are_refused_before_v8_setup_or_cargo(self):
        with tempfile.TemporaryDirectory() as temp:
            present = Path(temp) / "present"
            present.write_bytes(b"fixture")
            for inputs in (
                {},
                {"RUSTY_V8_ARCHIVE": str(present)},
                {"RUSTY_V8_SRC_BINDING_PATH": str(present)},
                {
                    "RUSTY_V8_ARCHIVE": str(present),
                    "RUSTY_V8_SRC_BINDING_PATH": str(Path(temp) / "missing"),
                },
                {"V8_FROM_SOURCE": "1"},
            ):
                with (
                    self.subTest(inputs=inputs),
                    patch.dict(os.environ, inputs, clear=True),
                    patch.object(cargo, "cargo_profile_output_dir", return_value=output_dir(temp)),
                    patch.object(cargo, "cargo_v8_env") as v8_setup,
                    patch.object(cargo.subprocess, "run") as run,
                    self.assertRaisesRegex(RuntimeError, "Audex offline package builds"),
                ):
                    build(Path(temp), "audex")
                v8_setup.assert_not_called()
                run.assert_not_called()

    def test_audex_build_is_locked_and_offline_with_local_v8_inputs(self):
        with tempfile.TemporaryDirectory() as temp:
            root = output_dir(temp)
            inputs = {
                "RUSTY_V8_ARCHIVE": str(root / "codex"),
                "RUSTY_V8_SRC_BINDING_PATH": str(root / "bwrap"),
            }
            with (
                patch.dict(os.environ, inputs, clear=True),
                patch.object(cargo, "cargo_profile_output_dir", return_value=root),
                patch.object(cargo, "cargo_v8_env", return_value={}) as v8_setup,
                patch.object(cargo.subprocess, "run") as run,
            ):
                build(root, "audex")
            command = run.call_args.args[0]
            self.assertIn("--locked", command)
            self.assertIn("--offline", command)
            self.assertIn("audex", command)
            self.assertNotIn("codex", command)
            v8_setup.assert_called_once_with(GNU.target)

    def test_prebuilt_code_mode_host_needs_no_v8_inputs(self):
        with tempfile.TemporaryDirectory() as temp:
            root = output_dir(temp)
            with (
                patch.dict(os.environ, {}, clear=True),
                patch.object(cargo, "cargo_profile_output_dir", return_value=root),
                patch.object(cargo, "cargo_v8_env", side_effect=AssertionError("V8 setup")),
                patch.object(cargo.subprocess, "run") as run,
            ):
                build(root, "audex", code_mode_host_bin=root / "codex-code-mode-host")
            command = run.call_args.args[0]
            self.assertNotIn("codex-code-mode-host", command)
            self.assertIsNone(run.call_args.kwargs["env"])

    def test_codex_variant_keeps_upstream_v8_selection(self):
        with tempfile.TemporaryDirectory() as temp:
            root = output_dir(temp)
            with (
                patch.dict(os.environ, {}, clear=True),
                patch.object(cargo, "cargo_profile_output_dir", return_value=root),
                patch.object(cargo, "cargo_v8_env", return_value={}) as v8_setup,
                patch.object(cargo.subprocess, "run") as run,
            ):
                build(root, "codex")
            v8_setup.assert_called_once_with(GNU.target)
            self.assertNotIn("--offline", run.call_args.args[0])

    def test_acquisition_authenticates_the_manifest_against_the_pin(self):
        forged = "0" * 64

        def serve(url: str, dest: Path) -> None:
            dest.parent.mkdir(parents=True, exist_ok=True)
            dest.write_text(f"{forged}  any\n", encoding="utf-8")

        with (
            tempfile.TemporaryDirectory() as temp,
            patch.object(audex_v8, "download_file", side_effect=serve) as download,
        ):
            with self.assertRaisesRegex(RuntimeError, "does not match its trusted SHA-256"):
                audex_v8.fetch_codex_v8_artifacts(
                    GNU, version="152.2.0", cache_root=Path(temp)
                )
            download.assert_called_once()
            self.assertFalse(any(Path(temp).rglob("*.sha256")))

    def test_acquisition_reuses_a_verified_cache_without_network(self):
        version = audex_v8.resolved_v8_crate_version()
        with tempfile.TemporaryDirectory() as temp:
            cache = Path(temp) / f"rusty-v8-{version}-{GNU.target}"
            cache.mkdir()
            names = [
                f"librusty_v8_{audex_v8.V8_ARTIFACT_PROFILE}_{GNU.target}.a.gz",
                f"src_binding_{audex_v8.V8_ARTIFACT_PROFILE}_{GNU.target}.rs",
            ]
            for name in names:
                (cache / name).write_bytes(name.encode())
            manifest = cache / f"rusty_v8_{audex_v8.V8_ARTIFACT_PROFILE}_{GNU.target}.sha256"
            manifest.write_text(
                "".join(
                    f"{audex_v8.hashlib.sha256(name.encode()).hexdigest()}  {name}\n"
                    for name in names
                ),
                encoding="utf-8",
            )
            with (
                patch.object(audex_v8, "verify_release_checksum_manifest"),
                patch.object(
                    audex_v8, "download_file", side_effect=AssertionError("network")
                ),
            ):
                pair = audex_v8.fetch_codex_v8_artifacts(
                    GNU, version=version, cache_root=Path(temp)
                )
            self.assertEqual((pair.archive.name, pair.binding.name), tuple(names))
