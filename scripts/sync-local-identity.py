#!/usr/bin/python3
"""Sync user-scoped Linux desktop entry and hicolor icons for local visuAlysium runs.

Writes only beneath XDG_DATA_HOME (default ~/.local/share), tracks owned file
hashes in <data_home>/visualysium/local-identity.json, preserves any unrelated
or user-modified files, and updates GTK/desktop caches only when files change.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

APP_ID = "io.github.visualysium.Visualysium"
ICON_SIZES = (16, 22, 24, 32, 48, 64, 96, 128, 192, 256, 512)


def resolve_data_home() -> Path:
    raw = os.environ.get("XDG_DATA_HOME", "").strip()
    if raw and os.path.isabs(raw):
        return Path(raw)
    return Path.home() / ".local" / "share"


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_file(path: Path) -> str:
    return sha256_bytes(path.read_bytes())


def desktop_escape_exec_arg(arg: str) -> str:
    escaped = (
        arg.replace("\\", "\\\\")
        .replace('"', '\\"')
        .replace("`", "\\`")
        .replace("$", "\\$")
        .replace("%", "%%")
    )
    return f'"{escaped}"'


def render_desktop_entry(run_local: Path, release: bool) -> bytes:
    exec_parts = [desktop_escape_exec_arg(str(run_local.resolve()))]
    if release:
        exec_parts.append("--release")
    exec_parts.extend(["--no-build", "--", "%F"])
    content = (
        "[Desktop Entry]\n"
        "Type=Application\n"
        "Name=visuAlysium\n"
        "GenericName=Photo Editor\n"
        "Comment=Browse, view and edit photographs\n"
        f"Exec={' '.join(exec_parts)}\n"
        f"Icon={APP_ID}\n"
        "Terminal=false\n"
        "Categories=Graphics;Photography;\n"
        f"StartupWMClass={APP_ID}\n"
        "DBusActivatable=false\n"
        "X-Visualysium-Local=true\n"
    )
    return content.encode("utf-8")


def generate_icon_bytes(master_path: Path, size: int) -> bytes:
    if size == 512:
        return master_path.read_bytes()
    try:
        from PIL import Image  # type: ignore

        with Image.open(master_path) as image:
            rgba = image.convert("RGBA")
            # Premultiply alpha before Lanczos downsampling to avoid dark fringes.
            r, g, b, a = rgba.split()
            alpha_f = a.load()
            r_l, g_l, b_l = r.load(), g.load(), b.load()
            w, h = rgba.size
            premul = Image.new("RGBA", (w, h))
            p_l = premul.load()
            for y in range(h):
                for x in range(w):
                    av = alpha_f[x, y]
                    if av == 0:
                        p_l[x, y] = (0, 0, 0, 0)
                    elif av == 255:
                        p_l[x, y] = (r_l[x, y], g_l[x, y], b_l[x, y], 255)
                    else:
                        p_l[x, y] = (
                            (r_l[x, y] * av + 127) // 255,
                            (g_l[x, y] * av + 127) // 255,
                            (b_l[x, y] * av + 127) // 255,
                            av,
                        )
            scaled = premul.resize((size, size), Image.Resampling.LANCZOS)
            out = Image.new("RGBA", (size, size))
            s_l, o_l = scaled.load(), out.load()
            for y in range(size):
                for x in range(size):
                    pr, pg, pb, pa = s_l[x, y]
                    if pa == 0:
                        o_l[x, y] = (0, 0, 0, 0)
                    elif pa == 255:
                        o_l[x, y] = (pr, pg, pb, 255)
                    else:
                        o_l[x, y] = (
                            min(255, (pr * 255 + pa // 2) // pa),
                            min(255, (pg * 255 + pa // 2) // pa),
                            min(255, (pb * 255 + pa // 2) // pa),
                            pa,
                        )
            from io import BytesIO

            buf = BytesIO()
            out.save(buf, format="PNG", optimize=True)
            return buf.getvalue()
    except ImportError:
        import gi  # type: ignore

        gi.require_version("GdkPixbuf", "2.0")
        from gi.repository import GdkPixbuf  # type: ignore

        pixbuf = GdkPixbuf.Pixbuf.new_from_file(str(master_path))
        scaled = pixbuf.scale_simple(size, size, GdkPixbuf.InterpType.HYPER)
        ok, data = scaled.save_to_bufferv("png", [], [])
        if not ok:
            raise RuntimeError(f"failed to encode {size}x{size} PNG via GdkPixbuf")
        return bytes(data)


def atomic_write(path: Path, data: bytes) -> None:
    path.parent.mkdir(parents=True, exist_ok=True, mode=0o755)
    fd, tmp_name = tempfile.mkstemp(prefix=f".{path.name}.", dir=str(path.parent))
    try:
        with os.fdopen(fd, "wb") as handle:
            handle.write(data)
            handle.flush()
            os.fsync(handle.fileno())
        os.chmod(tmp_name, 0o644)
        os.replace(tmp_name, path)
    except Exception:
        try:
            os.unlink(tmp_name)
        except OSError:
            pass
        raise


def load_manifest(manifest_path: Path) -> dict[str, str]:
    if not manifest_path.is_file():
        return {}
    try:
        parsed = json.loads(manifest_path.read_text(encoding="utf-8"))
        files = parsed.get("files", {})
        if isinstance(files, dict):
            return {str(k): str(v) for k, v in files.items()}
    except Exception:
        pass
    return {}


def save_manifest(manifest_path: Path, repo_root: Path, files: dict[str, str]) -> None:
    payload = {
        "version": 1,
        "application_id": APP_ID,
        "repo_root": str(repo_root.resolve()),
        "files": dict(sorted(files.items())),
    }
    atomic_write(manifest_path, (json.dumps(payload, indent=2) + "\n").encode("utf-8"))


def publish_owned_file(
    path: Path,
    content: bytes,
    owned: dict[str, str],
    warnings: list[str],
) -> tuple[bool, str | None]:
    key = str(path)
    digest = sha256_bytes(content)
    if path.exists():
        current = sha256_file(path)
        if current == digest:
            owned[key] = digest
            return False, None
        recorded = owned.get(key)
        if recorded is None or recorded != current:
            warnings.append(
                f"preserving existing non-owned or locally edited file: {path}"
            )
            return False, recorded
    atomic_write(path, content)
    owned[key] = digest
    return True, digest


def validate_desktop_bytes(content: bytes) -> None:
    validator = shutil.which("desktop-file-validate")
    if not validator:
        return
    with tempfile.NamedTemporaryFile(
        prefix=f"{APP_ID}.", suffix=".desktop", delete=False
    ) as tmp:
        tmp.write(content)
        tmp_path = tmp.name
    try:
        result = subprocess.run(
            [validator, tmp_path], capture_output=True, text=True, check=False
        )
        if result.returncode != 0:
            raise RuntimeError(
                f"desktop-file-validate failed: {result.stderr.strip() or result.stdout.strip()}"
            )
    finally:
        try:
            os.unlink(tmp_path)
        except OSError:
            pass


def update_caches(data_home: Path, icons_changed: bool, desktop_changed: bool) -> None:
    hicolor = data_home / "icons" / "hicolor"
    if icons_changed and hicolor.is_dir():
        try:
            os.utime(hicolor, None)
        except OSError:
            pass
        tool = shutil.which("gtk4-update-icon-cache") or shutil.which(
            "gtk-update-icon-cache"
        )
        if tool:
            subprocess.run(
                [tool, "-f", "-t", "-q", str(hicolor)],
                capture_output=True,
                check=False,
            )
    apps_dir = data_home / "applications"
    if desktop_changed and apps_dir.is_dir():
        tool = shutil.which("update-desktop-database")
        if tool:
            subprocess.run(
                [tool, "-q", str(apps_dir)],
                capture_output=True,
                check=False,
            )


def uninstall_identity(data_home: Path) -> int:
    manifest_path = data_home / "visualysium" / "local-identity.json"
    owned = load_manifest(manifest_path)
    if not owned:
        return 0
    icons_changed = False
    desktop_changed = False
    remaining: dict[str, str] = {}
    for raw_path, digest in owned.items():
        path = Path(raw_path)
        if not path.exists():
            continue
        if sha256_file(path) != digest:
            print(
                f"visuAlysium identity: keeping locally modified file {path}",
                file=sys.stderr,
            )
            remaining[raw_path] = digest
            continue
        path.unlink()
        if path.suffix == ".desktop":
            desktop_changed = True
        elif path.suffix == ".png":
            icons_changed = True
    if remaining:
        save_manifest(manifest_path, Path.cwd(), remaining)
    elif manifest_path.exists():
        manifest_path.unlink()
    update_caches(data_home, icons_changed, desktop_changed)
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description="Sync local Linux visuAlysium identity.")
    parser.add_argument("--release", action="store_true", help="Point .desktop Exec at --release.")
    parser.add_argument("--uninstall", action="store_true", help="Remove owned local identity files.")
    args = parser.parse_args()

    repo_root = Path(__file__).resolve().parent.parent
    data_home = resolve_data_home()

    if args.uninstall:
        return uninstall_identity(data_home)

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
    run_local = repo_root / "scripts" / "run-local.sh"
    if not master_icon.is_file() or not run_local.is_file():
        print(
            f"visuAlysium identity: missing master icon or launcher in {repo_root}",
            file=sys.stderr,
        )
        return 1

    manifest_path = data_home / "visualysium" / "local-identity.json"
    owned = load_manifest(manifest_path)
    warnings: list[str] = []

    icons_changed = False
    for size in ICON_SIZES:
        icon_dest = (
            data_home
            / "icons"
            / "hicolor"
            / f"{size}x{size}"
            / "apps"
            / f"{APP_ID}.png"
        )
        icon_bytes = generate_icon_bytes(master_icon, size)
        changed, _ = publish_owned_file(icon_dest, icon_bytes, owned, warnings)
        icons_changed = icons_changed or changed

    desktop_bytes = render_desktop_entry(run_local, release=args.release)
    validate_desktop_bytes(desktop_bytes)
    desktop_dest = data_home / "applications" / f"{APP_ID}.desktop"
    desktop_changed, _ = publish_owned_file(desktop_dest, desktop_bytes, owned, warnings)

    if icons_changed or desktop_changed or not manifest_path.exists():
        save_manifest(manifest_path, repo_root, owned)
    update_caches(data_home, icons_changed, desktop_changed)

    for warning in warnings:
        print(f"visuAlysium identity: {warning}", file=sys.stderr)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
