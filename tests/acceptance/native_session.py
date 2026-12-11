#!/usr/bin/env python3
"""Run one command in an owned private X11/D-Bus/XDG test session."""
import argparse
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile


def mounts():
    """Read Linux mount identities without touching a possibly disconnected FUSE."""
    def unescape(value):
        return re.sub(r"\\([0-7]{3})", lambda m: chr(int(m[1], 8)), value)

    result = []
    for line in Path("/proc/self/mountinfo").read_text().splitlines():
        left, right = line.split(" - ", 1)
        fields, filesystem = left.split(), right.split()
        result.append((
            int(fields[0]), Path(unescape(fields[4])),
            filesystem[0], unescape(filesystem[1]), set(filesystem[2].split(",")),
        ))
    return result


def cleanup_owned(owned, baseline):
    # owned is exclusively created by this invocation, before the session starts.
    # Never stat the doc mount: after the private bus exits it can return errno103.
    def inside(mount):
        return mount[1] == owned or owned in mount[1].parents

    current = [m for m in mounts() if inside(m)]
    for identity, path, kind, source, options in current:
        if not (
            identity not in baseline
            and path == owned / "runtime_dir" / "doc"
            and kind == "fuse.portal"
            and source == "portal"
            and f"user_id={os.getuid()}" in options
        ):
            raise RuntimeError(f"refusing cleanup of unrecognized mount: {path}")
    unmount_error = None
    if current:
        tool = shutil.which("fusermount3") or shutil.which("fusermount")
        if tool is None:
            raise RuntimeError("owned document mount requires fusermount3 or fusermount")
        # Normal unprivileged unmount; no recursive or lazy unmount.
        try:
            subprocess.run([tool, "-u", str(current[0][1])], check=True, timeout=15)
        except (OSError, subprocess.SubprocessError) as error:
            # The private portal can remove its mount after our first observation
            # but before fusermount runs. Only a fresh mount-table read can
            # establish whether cleanup is now safe.
            unmount_error = error
    if any(inside(m) for m in mounts()):
        if unmount_error is not None:
            raise RuntimeError(
                f"mount remains under owned session: {owned}; unmount failed: {unmount_error}"
            ) from unmount_error
        raise RuntimeError(f"mount remains under owned session: {owned}")
    shutil.rmtree(owned)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--scale", required=True, choices=("1", "2"))
    parser.add_argument("command", nargs=argparse.REMAINDER)
    args = parser.parse_args()
    command = args.command
    if command[:1] == ["--"]:
        command = command[1:]
    if not command:
        parser.error("a command is required after --")
    # Do not let a caller redirect runtime output into the source tree.
    baseline = {m[0] for m in mounts()}
    owned = Path(tempfile.mkdtemp(prefix="visualysium-native-", dir="/tmp"))
    status = 1
    try:
        env = os.environ.copy()
        for name in ("RUNTIME_DIR", "CONFIG_HOME", "CACHE_HOME", "STATE_HOME", "DATA_HOME"):
            path = Path(owned) / name.lower()
            path.mkdir(mode=0o700)
            env["XDG_" + name] = str(path)
        for name in (
            "DISPLAY", "WAYLAND_DISPLAY", "DBUS_SESSION_BUS_ADDRESS",
            "DBUS_SESSION_BUS_PID", "XAUTHORITY", "GTK_MODULES", "GTK_PATH",
            "GTK_THEME", "GDK_DEBUG", "GSK_DEBUG", "GDK_DPI_SCALE",
        ):
            env.pop(name, None)
        env.update(
            GDK_BACKEND="x11",
            GSK_RENDERER="cairo",
            GDK_SCALE=args.scale,
            VISUALYSIUM_PRIVATE_DISPLAY="1",
            GTK_IM_MODULE="simple",
            GIO_USE_VFS="local",
            GSETTINGS_BACKEND="memory",
        )
        # xvfb-run owns its Xauthority file and server, dbus-run-session owns its bus.
        result = subprocess.run(
            ["dbus-run-session", "--", "xvfb-run", "-a", "-s",
             "-screen 0 3840x2160x24", *command],
            env=env, check=False,
        )
        status = result.returncode if result.returncode >= 0 else 128 - result.returncode
    finally:
        try:
            cleanup_owned(owned, baseline)
        except (OSError, RuntimeError, subprocess.SubprocessError) as error:
            # Preserve a failed child's status, but never turn failed cleanup into
            # a pass. Retain the directory for diagnosis instead of crossing a mount.
            print(f"native session cleanup failed; retained {owned}: {error}", file=sys.stderr)
            if status == 0:
                status = 1
    return status


if __name__ == "__main__":
    raise SystemExit(main())
