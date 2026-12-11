"""Headless isolation/failure checks; fake session tools never open a display."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

import native_session

WRAPPER = Path(__file__).with_name("native_session.py")


class NativeSession(unittest.TestCase):
    def test_mount_table_decodes_paths_without_filesystem_traversal(self):
        table = (
            "731 1 0:99 / /tmp/owned\\040session/runtime_dir/doc rw,nosuid - "
            f"fuse.portal portal rw,user_id={os.getuid()},group_id={os.getgid()}\n"
        )
        with mock.patch.object(Path, "read_text", return_value=table), \
                mock.patch.object(Path, "stat", side_effect=ConnectionAbortedError(103, "disconnected")), \
                mock.patch.object(Path, "iterdir", side_effect=AssertionError("must not traverse")):
            self.assertEqual(native_session.mounts(), [
                (731, Path("/tmp/owned session/runtime_dir/doc"), "fuse.portal", "portal",
                 {"rw", f"user_id={os.getuid()}", f"group_id={os.getgid()}"}),
            ])

    def test_disconnected_portal_is_unmounted_before_recursive_cleanup(self):
        with tempfile.TemporaryDirectory(prefix="visualysium-mount-check-") as parent:
            owned = Path(parent) / "owned"
            doc = owned / "runtime_dir" / "doc"
            doc.mkdir(parents=True)
            # A mount-table observation needs no stat/scandir on disconnected doc.
            portal = (731, doc, "fuse.portal", "portal", {f"user_id={os.getuid()}"})
            events = []

            def unmount(argv, **kwargs):
                self.assertEqual(argv, ["/fake/fusermount3", "-u", str(doc)])
                self.assertTrue(kwargs["check"])
                events.append("unmount")
                return subprocess.CompletedProcess(argv, 0)

            real_rmtree = native_session.shutil.rmtree

            def remove(path):
                self.assertEqual(events, ["unmount"])
                events.append("remove")
                real_rmtree(path)

            with mock.patch.object(native_session, "mounts", side_effect=[
                [portal], [],
            ]), mock.patch.object(native_session.shutil, "which", return_value="/fake/fusermount3"), \
                    mock.patch.object(native_session.subprocess, "run", side_effect=unmount), \
                    mock.patch.object(native_session.shutil, "rmtree", side_effect=remove):
                native_session.cleanup_owned(owned, set())
            self.assertEqual(events, ["unmount", "remove"])
            self.assertFalse(owned.exists())
            self.assertTrue(Path(parent).exists())

    def test_unmount_failure_missing_tool_or_remaining_mount_never_recurses(self):
        for failure in ("missing", "exit", "still-mounted"):
            with self.subTest(failure=failure), tempfile.TemporaryDirectory() as parent:
                owned = Path(parent) / "owned"
                doc = owned / "runtime_dir" / "doc"
                doc.mkdir(parents=True)
                portal = (731, doc, "fuse.portal", "portal", {f"user_id={os.getuid()}"})
                with mock.patch.object(native_session, "mounts", return_value=[portal]), \
                        mock.patch.object(native_session.shutil, "which",
                                          return_value=None if failure == "missing" else "/fake/fusermount3"), \
                        mock.patch.object(native_session.subprocess, "run",
                                          side_effect=subprocess.CalledProcessError(1, "fusermount3")
                                          if failure == "exit" else None), \
                        mock.patch.object(native_session.shutil, "rmtree") as remove:
                    with self.assertRaises((RuntimeError, subprocess.CalledProcessError)):
                        native_session.cleanup_owned(owned, set())
                    remove.assert_not_called()
                self.assertTrue(doc.is_dir())

    def test_failed_unmount_with_absent_mount_cleans_owned_root(self):
        with tempfile.TemporaryDirectory() as parent:
            owned = Path(parent) / "owned"
            doc = owned / "runtime_dir" / "doc"
            doc.mkdir(parents=True)
            portal = (731, doc, "fuse.portal", "portal", {f"user_id={os.getuid()}"})
            events = []
            real_rmtree = native_session.shutil.rmtree

            def observe():
                events.append("observe")
                return [portal] if len(events) == 1 else []

            def unmount(argv, **kwargs):
                self.assertEqual(argv, ["/fake/fusermount3", "-u", str(doc)])
                self.assertTrue(kwargs["check"])
                events.append("unmount-failed")
                raise subprocess.CalledProcessError(1, argv)

            def remove(path):
                self.assertEqual(events, ["observe", "unmount-failed", "observe"])
                events.append("remove")
                real_rmtree(path)

            with mock.patch.object(native_session, "mounts", side_effect=observe), \
                    mock.patch.object(native_session.shutil, "which", return_value="/fake/fusermount3"), \
                    mock.patch.object(native_session.subprocess, "run", side_effect=unmount), \
                    mock.patch.object(native_session.shutil, "rmtree", side_effect=remove):
                native_session.cleanup_owned(owned, set())
            self.assertFalse(owned.exists())
            self.assertTrue(Path(parent).exists())

    def test_failed_unmount_requires_positive_absence_before_recursing(self):
        for residual in ("portal", "unknown", "unreadable"):
            with self.subTest(residual=residual), tempfile.TemporaryDirectory() as parent:
                owned = Path(parent) / "owned"
                doc = owned / "runtime_dir" / "doc"
                doc.mkdir(parents=True)
                portal = (731, doc, "fuse.portal", "portal", {f"user_id={os.getuid()}"})
                after = {
                    "portal": [portal],
                    "unknown": [(732, owned / "other", "tmpfs", "tmpfs", set())],
                    "unreadable": OSError("mount table unavailable"),
                }[residual]
                with mock.patch.object(native_session, "mounts", side_effect=[[portal], after]) as table, \
                        mock.patch.object(native_session.shutil, "which", return_value="/fake/fusermount3"), \
                        mock.patch.object(native_session.subprocess, "run",
                                          side_effect=subprocess.CalledProcessError(1, "fusermount3")) as unmount, \
                        mock.patch.object(native_session.shutil, "rmtree") as remove:
                    with self.assertRaises((RuntimeError, OSError, subprocess.CalledProcessError)):
                        native_session.cleanup_owned(owned, set())
                    self.assertEqual(table.call_count, 2, "failed unmount must re-read mount table")
                    unmount.assert_called_once()
                    remove.assert_not_called()
                self.assertTrue(doc.is_dir())

    def test_unowned_mounts_are_never_unmounted_or_traversed(self):
        with tempfile.TemporaryDirectory() as parent:
            owned = Path(parent) / "owned"
            owned.mkdir()
            doc = owned / "runtime_dir" / "doc"
            uid = {f"user_id={os.getuid()}"}
            for mount, baseline in (
                ((731, doc, "fuse.portal", "portal", uid), {731}),
                ((731, doc, "fuse.portal", "portal", {"user_id=999999"}), set()),
                ((731, doc, "tmpfs", "tmpfs", uid), set()),
                ((731, doc, "fuse.portal", "unrecognized", uid), set()),
                ((731, owned, "fuse.portal", "portal", uid), set()),
                ((731, owned / "other", "fuse.portal", "portal", uid), set()),
                ((731, doc / "nested", "fuse.portal", "portal", uid), set()),
            ):
                with self.subTest(mount=mount, baseline=baseline), \
                        mock.patch.object(native_session, "mounts", return_value=[mount]), \
                        mock.patch.object(native_session.subprocess, "run") as unmount, \
                        mock.patch.object(native_session.shutil, "rmtree") as remove:
                    with self.assertRaises(RuntimeError):
                        native_session.cleanup_owned(owned, baseline)
                    unmount.assert_not_called()
                    remove.assert_not_called()
            outside = (731, Path(str(owned) + "-operator") / "doc", "fuse.portal", "portal", uid)
            with mock.patch.object(native_session, "mounts", return_value=[outside]), \
                    mock.patch.object(native_session.subprocess, "run") as unmount:
                native_session.cleanup_owned(owned, set())
                unmount.assert_not_called()

    def test_command_launch_error_still_cleans_owned_root(self):
        with tempfile.TemporaryDirectory() as parent:
            owned = Path(parent) / "owned"
            owned.mkdir()
            with mock.patch.object(sys, "argv", [str(WRAPPER), "--scale", "1", "--", "missing"]), \
                    mock.patch.object(native_session.tempfile, "mkdtemp", return_value=str(owned)), \
                    mock.patch.object(native_session.subprocess, "run", side_effect=FileNotFoundError("missing")):
                with self.assertRaises(FileNotFoundError):
                    native_session.main()
            self.assertFalse(owned.exists())

    def test_child_status_survives_successful_portal_cleanup(self):
        for status, unmount_fails in ((s, f) for s in (0, 37, -15) for f in (False, True)):
            with self.subTest(status=status, unmount_fails=unmount_fails), tempfile.TemporaryDirectory() as parent:
                owned = Path(parent) / "owned"
                owned.mkdir()
                doc = owned / "runtime_dir" / "doc"
                portal = (731, doc, "fuse.portal", "portal", {f"user_id={os.getuid()}"})

                def run(argv, **kwargs):
                    if argv[0] == "dbus-run-session":
                        doc.mkdir()
                        return subprocess.CompletedProcess(argv, status)
                    self.assertEqual(argv, ["/fake/fusermount3", "-u", str(doc)])
                    self.assertTrue(kwargs["check"])
                    if unmount_fails:
                        raise subprocess.CalledProcessError(1, argv)
                    return subprocess.CompletedProcess(argv, 0)

                with mock.patch.object(sys, "argv", [str(WRAPPER), "--scale", "1", "--", "true"]), \
                        mock.patch.object(native_session.tempfile, "mkdtemp", return_value=str(owned)), \
                        mock.patch.object(native_session, "mounts", side_effect=[[], [portal], []]), \
                        mock.patch.object(native_session.shutil, "which", return_value="/fake/fusermount3"), \
                        mock.patch.object(native_session.subprocess, "run", side_effect=run):
                    self.assertEqual(native_session.main(), status if status >= 0 else 128 - status)
                self.assertFalse(owned.exists())
                self.assertTrue(Path(parent).exists())

    def test_cleanup_error_is_visible_and_preserves_child_failure(self):
        for status, expected in ((0, 1), (37, 37), (-15, 143)):
            with self.subTest(status=status), tempfile.TemporaryDirectory() as owned:
                with mock.patch.object(sys, "argv", [str(WRAPPER), "--scale", "1", "--", "true"]), \
                        mock.patch.object(native_session.tempfile, "mkdtemp", return_value=owned), \
                        mock.patch.object(native_session.subprocess, "run",
                                          return_value=subprocess.CompletedProcess([], status)), \
                        mock.patch.object(native_session, "cleanup_owned",
                                          side_effect=RuntimeError("mount remains")), \
                        mock.patch("sys.stderr") as stderr:
                    self.assertEqual(native_session.main(), expected)
                    self.assertIn("mount remains", "".join(str(c) for c in stderr.write.call_args_list))

    def test_isolation_lifetime_and_command_status_at_each_scale(self):
        for scale in ("1", "2"):
            with self.subTest(scale=scale), tempfile.TemporaryDirectory(
                prefix="visualysium-wrapper-check-", dir="/tmp"
            ) as directory:
                root = Path(directory)
                # Both standard session tools are replaced only in this focused test.
                dbus = root / "dbus-run-session"
                dbus.write_text('#!/bin/sh\n[ "$1" = "--" ] || exit 91\nshift\nexec "$@"\n')
                xvfb = root / "xvfb-run"
                xvfb.write_text(
                    '#!/bin/sh\n[ "$1" = "-a" ] || exit 92\n'
                    '[ "$2" = "-s" ] || exit 93\n'
                    '[ "$3" = "-screen 0 3840x2160x24" ] || exit 94\n'
                    'shift 3\nexec "$@"\n'
                )
                dbus.chmod(0o700)
                xvfb.chmod(0o700)
                result_path = root / "observed.json"
                probe = root / "probe.py"
                probe.write_text(
                    "import json,os,pathlib,stat,sys\n"
                    "names=['XDG_'+x for x in ['RUNTIME_DIR','CONFIG_HOME','CACHE_HOME','STATE_HOME','DATA_HOME']]\n"
                    "observed=dict(os.environ)\n"
                    "assert len({observed[x] for x in names}) == 5\n"
                    "for name in names:\n"
                    " p=pathlib.Path(observed[name])\n"
                    " assert p.is_dir() and stat.S_IMODE(p.stat().st_mode)==0o700\n"
                    " assert str(p).startswith('/tmp/visualysium-native-')\n"
                    "pathlib.Path(sys.argv[1]).write_text(json.dumps(observed))\n"
                    "sys.exit(37)\n"
                )
                env = os.environ.copy()
                env.update(
                    PATH=str(root) + ":" + env["PATH"],
                    DISPLAY="operator-display-must-not-survive",
                    WAYLAND_DISPLAY="operator-wayland",
                    DBUS_SESSION_BUS_ADDRESS="operator-bus",
                    GTK_MODULES="parent-module",
                    GDK_DPI_SCALE="9",
                )
                result = subprocess.run(
                    [sys.executable, str(WRAPPER), "--scale", scale, "--",
                     sys.executable, str(probe), str(result_path)],
                    env=env, capture_output=True, check=False,
                )
                self.assertEqual(result.returncode, 37, result.stderr.decode())
                observed = json.loads(result_path.read_text())
                for name in (
                    "DISPLAY", "WAYLAND_DISPLAY", "DBUS_SESSION_BUS_ADDRESS",
                    "GTK_MODULES", "GDK_DPI_SCALE",
                ):
                    self.assertNotIn(name, observed)
                for name, value in {
                    "GDK_BACKEND": "x11", "GSK_RENDERER": "cairo", "GDK_SCALE": scale,
                    "VISUALYSIUM_PRIVATE_DISPLAY": "1", "GTK_IM_MODULE": "simple",
                    "GIO_USE_VFS": "local", "GSETTINGS_BACKEND": "memory",
                }.items():
                    self.assertEqual(observed[name], value)
                for name in ("HOME", "RUSTUP_HOME"):
                    self.assertEqual(observed.get(name), env.get(name))
                for name in (
                    "XDG_RUNTIME_DIR", "XDG_CONFIG_HOME", "XDG_CACHE_HOME",
                    "XDG_STATE_HOME", "XDG_DATA_HOME",
                ):
                    self.assertFalse(Path(observed[name]).exists(), "owned XDG cleanup")
                self.assertTrue(root.exists(), "unowned parent must survive cleanup")

    def test_invalid_cli_fails_before_starting_any_session(self):
        for args in ([], ["--scale", "3", "--", "true"], ["--scale", "1", "--"]):
            result = subprocess.run(
                [sys.executable, str(WRAPPER), *args],
                capture_output=True, check=False,
            )
            self.assertEqual(result.returncode, 2)


if __name__ == "__main__":
    unittest.main()
