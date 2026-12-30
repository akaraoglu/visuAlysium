#!/usr/bin/python3
"""Build a distributable binary .deb package for visuAlysium (no source code)."""

from __future__ import annotations

import argparse
import hashlib
import importlib.util
import os
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

sys.dont_write_bytecode = True

APP_ID = "io.github.visualysium.Visualysium"
PACKAGE_NAME = "visualysium"
RECOMMENDS = (
    "libheif-plugin-libde265",
    "libheif-plugin-dav1d",
    "libheif-plugin-x265",
    "libheif-plugin-aomenc",
)


def load_identity_module(repo_root: Path):
    module_path = repo_root / "scripts" / "sync-local-identity.py"
    spec = importlib.util.spec_from_file_location("sync_local_identity", module_path)
    if spec is None or spec.loader is None:
        raise RuntimeError(f"unable to load {module_path}")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def read_workspace_version(repo_root: Path) -> str:
    cargo_toml = (repo_root / "Cargo.toml").read_text(encoding="utf-8")
    section = re.search(
        r"(?ms)^\[workspace\.package\]\s*(.*?)(?:^\[|\Z)", cargo_toml
    )
    if not section:
        raise RuntimeError("missing [workspace.package] in Cargo.toml")
    match = re.search(r'(?m)^version\s*=\s*"([^"]+)"', section.group(1))
    if not match:
        raise RuntimeError("missing version in [workspace.package]")
    return match.group(1)


def build_env() -> dict[str, str]:
    env = os.environ.copy()
    if Path("/tmp/visualysium-cargo-cache").is_dir() and not env.get("CARGO_HOME"):
        env["CARGO_HOME"] = "/tmp/visualysium-cargo-cache"
    if Path("/tmp/visualysium-cargo-target").is_dir() and not env.get(
        "CARGO_TARGET_DIR"
    ):
        env["CARGO_TARGET_DIR"] = "/tmp/visualysium-cargo-target"
    sdk = Path("/tmp/visualysium-native-sysroot/usr")
    if (sdk / "lib" / "x86_64-linux-gnu" / "pkgconfig").is_dir():
        env["PATH"] = f"{sdk / 'bin'}:{env.get('PATH', '')}"
        pc = f"{sdk / 'lib/x86_64-linux-gnu/pkgconfig'}:{sdk / 'share/pkgconfig'}"
        env["PKG_CONFIG_PATH"] = (
            f"{pc}:{env['PKG_CONFIG_PATH']}" if env.get("PKG_CONFIG_PATH") else pc
        )
        lib = str(sdk / "lib/x86_64-linux-gnu")
        env["LIBRARY_PATH"] = (
            f"{lib}:{env['LIBRARY_PATH']}" if env.get("LIBRARY_PATH") else lib
        )
        env["LD_LIBRARY_PATH"] = (
            f"{lib}:{env['LD_LIBRARY_PATH']}" if env.get("LD_LIBRARY_PATH") else lib
        )
    return env


def run(cmd: list[str], *, cwd: Path | None = None, env: dict[str, str] | None = None) -> str:
    result = subprocess.run(
        cmd,
        cwd=str(cwd) if cwd else None,
        env=env,
        capture_output=True,
        text=True,
        check=False,
    )
    if result.returncode != 0:
        detail = result.stderr.strip() or result.stdout.strip()
        raise RuntimeError(f"command failed ({result.returncode}): {' '.join(cmd)}\n{detail}")
    return result.stdout


def compute_shlib_depends(binary_path: Path) -> str:
    with tempfile.TemporaryDirectory(prefix="visualysium-shlibs.") as tmp:
        tmp_path = Path(tmp)
        (tmp_path / "debian").mkdir()
        (tmp_path / "debian" / "control").write_text(
            f"Source: {PACKAGE_NAME}\n\nPackage: {PACKAGE_NAME}\nArchitecture: any\n",
            encoding="utf-8",
        )
        # Analyze against standard system libraries (not temporary dev sysroots).
        clean_env = os.environ.copy()
        clean_env.pop("LD_LIBRARY_PATH", None)
        output = run(
            ["dpkg-shlibdeps", "-O", str(binary_path)], cwd=tmp_path, env=clean_env
        )
    for line in output.splitlines():
        if line.startswith("shlibs:Depends="):
            deps = line.split("=", 1)[1].strip()
            if deps:
                return deps
    raise RuntimeError(f"dpkg-shlibdeps returned no shlibs:Depends:\n{output}")


def render_desktop_file(repo_root: Path) -> bytes:
    template = (
        repo_root / "packaging" / "linux" / f"{APP_ID}.desktop.in"
    ).read_text(encoding="utf-8")
    rendered = re.sub(
        r"(?m)^Exec=.*$", "Exec=/usr/bin/visualysium %F", template
    )
    return rendered.encode("utf-8")


def write_file(path: Path, data: bytes, mode: int = 0o644) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(data)
    os.chmod(path, mode)


def build_md5sums(stage_root: Path) -> bytes:
    entries: list[str] = []
    for path in sorted(stage_root.rglob("*")):
        if not path.is_file():
            continue
        rel = path.relative_to(stage_root)
        if rel.parts and rel.parts[0] == "DEBIAN":
            continue
        digest = hashlib.md5(path.read_bytes()).hexdigest()
        entries.append(f"{digest}  {rel.as_posix()}\n")
    return "".join(entries).encode("utf-8")


def installed_size_kib(stage_root: Path) -> int:
    total_bytes = 0
    for path in stage_root.rglob("*"):
        if not path.is_file():
            continue
        rel = path.relative_to(stage_root)
        if rel.parts and rel.parts[0] == "DEBIAN":
            continue
        total_bytes += path.stat().st_size
    return max(1, (total_bytes + 1023) // 1024)


def main() -> int:
    parser = argparse.ArgumentParser(description="Build a binary .deb for visuAlysium.")
    parser.add_argument("--version", help="Override package version (default: Cargo.toml).")
    parser.add_argument(
        "--output-dir",
        default="dist",
        help="Output directory for the .deb artifact (default: dist).",
    )
    parser.add_argument(
        "--skip-build",
        action="store_true",
        help="Package the existing release binary without running cargo build.",
    )
    args = parser.parse_args()

    for tool in ("dpkg", "dpkg-deb", "dpkg-shlibdeps", "strip"):
        if not shutil.which(tool):
            print(f"error: required packaging tool not found: {tool}", file=sys.stderr)
            return 1

    repo_root = Path(__file__).resolve().parent.parent
    version = args.version or read_workspace_version(repo_root)
    arch = run(["dpkg", "--print-architecture"]).strip()
    env = build_env()
    target_dir = Path(env.get("CARGO_TARGET_DIR", str(repo_root / "target")))
    release_bin = target_dir / "release" / "visualysium"

    if not args.skip_build:
        print("Building release binary...")
        subprocess.run(
            [
                "cargo",
                "build",
                "--release",
                "--locked",
                "--offline",
                "-p",
                "visualysium-desktop",
                "--bin",
                "visualysium",
            ],
            cwd=str(repo_root),
            env=env,
            check=True,
        )

    if not release_bin.is_file():
        print(f"error: release binary not found at {release_bin}", file=sys.stderr)
        return 1

    identity = load_identity_module(repo_root)
    master_icon = (
        repo_root
        / "crates"
        / "visualysium-desktop"
        / "resources"
        / "icons"
        / "512x512"
        / "apps"
        / f"{APP_ID}.png"
    )
    if not master_icon.is_file():
        print(f"error: master icon not found at {master_icon}", file=sys.stderr)
        return 1

    output_dir = Path(args.output_dir)
    if not output_dir.is_absolute():
        output_dir = repo_root / output_dir
    output_dir.mkdir(parents=True, exist_ok=True)
    deb_path = output_dir / f"{PACKAGE_NAME}_{version}_{arch}.deb"

    with tempfile.TemporaryDirectory(prefix="visualysium-deb.") as tmp:
        stage = Path(tmp) / f"{PACKAGE_NAME}_{version}_{arch}"
        stage.mkdir(mode=0o755)

        # 1. Binary (stripped)
        staged_bin = stage / "usr" / "bin" / "visualysium"
        staged_bin.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(release_bin, staged_bin)
        os.chmod(staged_bin, 0o755)
        run(["strip", "--strip-unneeded", str(staged_bin)])

        # 2. Desktop entry (validated if desktop-file-validate is available)
        desktop_bytes = render_desktop_file(repo_root)
        identity.validate_desktop_bytes(desktop_bytes)
        write_file(
            stage / "usr" / "share" / "applications" / f"{APP_ID}.desktop",
            desktop_bytes,
            0o644,
        )
        service_template = repo_root / "packaging" / "linux" / f"{APP_ID}.service.in"
        write_file(
            stage / "usr" / "share" / "dbus-1" / "services" / f"{APP_ID}.service",
            service_template.read_bytes(),
            0o644,
        )

        # 3. Hicolor icons (16..512)
        for size in identity.ICON_SIZES:
            icon_bytes = identity.generate_icon_bytes(master_icon, size)
            write_file(
                stage
                / "usr"
                / "share"
                / "icons"
                / "hicolor"
                / f"{size}x{size}"
                / "apps"
                / f"{APP_ID}.png",
                icon_bytes,
                0o644,
            )

        # 4. Copyright / license notice
        copyright_text = (
            "Format: https://www.debian.org/doc/packaging-manuals/copyright-format/1.0/\n"
            f"Upstream-Name: visuAlysium\n"
            "Source: https://github.com/akaraoglu/visualysium_rust\n\n"
            "Files: *\n"
            "Copyright: visuAlysium contributors\n"
            "License: GPL-3.0-only\n"
            " On Debian and Ubuntu systems, the complete text of the GNU General\n"
            " Public License version 3 can be found in '/usr/share/common-licenses/GPL-3'.\n"
        )
        write_file(
            stage / "usr" / "share" / "doc" / PACKAGE_NAME / "copyright",
            copyright_text.encode("utf-8"),
            0o644,
        )

        # 5. DEBIAN control & maintainer scripts
        depends = compute_shlib_depends(staged_bin)
        size_kib = installed_size_kib(stage)
        control_text = (
            f"Package: {PACKAGE_NAME}\n"
            f"Version: {version}\n"
            "Section: graphics\n"
            "Priority: optional\n"
            f"Architecture: {arch}\n"
            f"Installed-Size: {size_kib}\n"
            f"Depends: {depends}\n"
            f"Recommends: {', '.join(RECOMMENDS)}\n"
            "Maintainer: visuAlysium Maintainers <noreply@users.noreply.github.com>\n"
            "Homepage: https://github.com/akaraoglu/visualysium_rust\n"
            "Description: Fast native photo browser, viewer, comparator, and non-destructive editor\n"
            " visuAlysium is a high-performance GTK4/libadwaita desktop application for\n"
            " browsing large image folders, viewing and comparing photographs side by side,\n"
            " and applying non-destructive colour, tone, and geometry edits.\n"
        )
        write_file(stage / "DEBIAN" / "control", control_text.encode("utf-8"), 0o644)

        cache_refresh = (
            "#!/bin/sh\n"
            "set -e\n"
            "if [ -d /usr/share/icons/hicolor ]; then\n"
            "    if command -v gtk4-update-icon-cache >/dev/null 2>&1; then\n"
            "        gtk4-update-icon-cache -f -t -q /usr/share/icons/hicolor || true\n"
            "    elif command -v gtk-update-icon-cache >/dev/null 2>&1; then\n"
            "        gtk-update-icon-cache -f -t -q /usr/share/icons/hicolor || true\n"
            "    fi\n"
            "fi\n"
            "if [ -d /usr/share/applications ] && command -v update-desktop-database >/dev/null 2>&1; then\n"
            "    update-desktop-database -q /usr/share/applications || true\n"
            "fi\n"
            "exit 0\n"
        ).encode("utf-8")
        write_file(stage / "DEBIAN" / "postinst", cache_refresh, 0o755)
        write_file(stage / "DEBIAN" / "postrm", cache_refresh, 0o755)
        write_file(stage / "DEBIAN" / "md5sums", build_md5sums(stage), 0o644)

        for directory in [stage, *stage.rglob("*")]:
            if directory.is_dir():
                os.chmod(directory, 0o755)

        run(
            [
                "dpkg-deb",
                "--root-owner-group",
                "-Zxz",
                "--build",
                str(stage),
                str(deb_path),
            ]
        )

    sha256 = hashlib.sha256(deb_path.read_bytes()).hexdigest()
    size_mb = deb_path.stat().st_size / (1024 * 1024)
    print(f"Built: {deb_path} ({size_mb:.2f} MiB)")
    print(f"SHA256: {sha256}")
    print(f"Install: sudo apt install ./{deb_path.name}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
