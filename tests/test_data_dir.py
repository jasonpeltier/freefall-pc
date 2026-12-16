"""~/.freefall holds the brain's control socket, so it must stay private (0700 / owner-only ACL)."""

import sys

import pytest

from freefall.server import socket_path
from freefall.tasks import TaskStore


def mode(path):
    return path.stat().st_mode & 0o777


def is_private(path) -> bool:
    if sys.platform == "win32":
        from freefall._win32 import inspect_path_acl

        return inspect_path_acl(path).owner_only
    return mode(path) == 0o700


def set_shared_acl(path, *, write: bool) -> None:
    from freefall._win32 import current_user_sid, set_path_sddl

    sid = current_user_sid()
    rights = "FA" if write else "FR"
    set_path_sddl(path, f"D:P(A;OICI;FA;;;{sid})(A;OICI;{rights};;;WD)")


@pytest.fixture
def home(tmp_path, monkeypatch):
    monkeypatch.setenv("HOME", str(tmp_path))
    monkeypatch.setenv("USERPROFILE", str(tmp_path))
    return tmp_path


def test_task_store_creates_a_private_data_dir(home):
    TaskStore(home / ".freefall" / "tasks.sqlite").close()
    assert is_private(home / ".freefall")


def test_cli_then_brain_works_on_a_fresh_home(home):
    TaskStore(home / ".freefall" / "tasks.sqlite").close()
    name = "control-8765.json" if sys.platform == "win32" else "control-8765.sock"
    assert socket_path(8765) == home / ".freefall" / name


def test_brain_tightens_a_dir_others_could_only_read(home):
    d = home / ".freefall"
    if sys.platform == "win32":
        d.mkdir()
        set_shared_acl(d, write=False)
    else:
        d.mkdir(mode=0o755)
        d.chmod(0o755)
    socket_path(8765)
    assert is_private(d)


@pytest.mark.parametrize("unsafe", [0o775, 0o777, 0o757])
def test_brain_still_refuses_a_dir_others_could_write(home, unsafe):
    d = home / ".freefall"
    d.mkdir()
    if sys.platform == "win32":
        from freefall._win32 import inspect_path_acl

        set_shared_acl(d, write=True)
        with pytest.raises(PermissionError):
            socket_path(8765)
        assert inspect_path_acl(d).others_can_write
    else:
        d.chmod(unsafe)
        with pytest.raises(PermissionError):
            socket_path(8765)
        assert mode(d) == unsafe
