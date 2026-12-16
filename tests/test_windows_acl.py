"""Windows-native ACL, locale, and foreground-window helpers."""

from __future__ import annotations

import os
import sys

import pytest


@pytest.mark.skipif(sys.platform != "win32", reason="Windows-only ACL and Win32 tests")
def test_windows_acl_restrict_and_inspect(tmp_path):
    from freefall._win32 import current_user_sid, inspect_path_acl, restrict_path_to_owner, set_path_sddl

    d = tmp_path / "private"
    d.mkdir()
    restrict_path_to_owner(d)
    assert inspect_path_acl(d).owner_only

    sid = current_user_sid()
    set_path_sddl(d, f"D:P(A;OICI;FA;;;{sid})(A;OICI;FR;;;WD)")
    acl = inspect_path_acl(d)
    assert acl.trusted_owner and acl.others_can_read and not acl.others_can_write

    set_path_sddl(d, f"D:P(A;OICI;FA;;;{sid})(A;OICI;FA;;;WD)")
    acl = inspect_path_acl(d)
    assert acl.trusted_owner and acl.others_can_read and acl.others_can_write

    restrict_path_to_owner(d)
    assert inspect_path_acl(d).owner_only


@pytest.mark.skipif(sys.platform != "win32", reason="Windows-only locale test")
def test_local_speech_reads_windows_locale(monkeypatch):
    from freefall.audio import local_speech

    monkeypatch.delenv("FREEFALL_SPEECH_LANGUAGE", raising=False)
    monkeypatch.delenv("LANG", raising=False)
    monkeypatch.setattr(local_speech, "_windows_locale", lambda: "de-DE")
    assert local_speech.language(("en", "fr", "de", "es")) == "de"

    monkeypatch.setattr(local_speech, "_windows_locale", lambda: "ja-JP")
    assert local_speech.language(("en", "fr", "de", "es")) == "en"


@pytest.mark.skipif(sys.platform != "win32", reason="Windows-only WinFrontApp test")
def test_win_front_app_reads_current_process_name():
    from freefall.act.focus import WinFrontApp, make_front_app

    front = make_front_app()
    assert isinstance(front, WinFrontApp)
    name = front.app_name(os.getpid())
    assert name is not None and "python" in name.lower()
