"""Small Win32 helpers shared by the Windows-only backends.

ctypes only: no new dependency, and nothing here is imported on other platforms
except for the shared tag constant (which is plain data).
"""

from __future__ import annotations

import ctypes
from dataclasses import dataclass
from pathlib import Path
import sys

# Marks our own injected events in dwExtraInfo so the input hook can tell
# agent input from real user input, like Quartz's kCGEventSourceUserData tag.
OUR_TAG = 0x05C7D1FE

_DPI_AWARE = False

# Well-known trusted Windows SIDs: SYSTEM, BUILTIN\Administrators, TrustedInstaller.
_SYSTEM_TRUSTED_SIDS = frozenset(
    {
        "S-1-5-18",
        "S-1-5-32-544",
        "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464",
    }
)
# Owner placeholder SIDs (OWNER RIGHTS, CREATOR OWNER): safe only when the object owner is trusted.
_OWNER_PLACEHOLDER_SIDS = frozenset({"S-1-3-4", "S-1-3-0"})

_SE_FILE_OBJECT = 1
_OWNER_SECURITY_INFORMATION = 0x00000001
_DACL_SECURITY_INFORMATION = 0x00000004
_PROTECTED_DACL_SECURITY_INFORMATION = 0x80000000
_SDDL_REVISION_1 = 1
_TOKEN_QUERY = 0x0008
_TOKEN_USER = 1
_ACL_SIZE_INFORMATION = 2
_ACCESS_ALLOWED_ACE_TYPE = 0
_INHERIT_ONLY_ACE = 0x08

_WRITE_MASK = (
    0x00000002  # FILE_WRITE_DATA / FILE_ADD_FILE
    | 0x00000004  # FILE_APPEND_DATA / FILE_ADD_SUBDIRECTORY
    | 0x00000010  # FILE_WRITE_EA
    | 0x00000100  # FILE_WRITE_ATTRIBUTES
    | 0x00010000  # DELETE
    | 0x00040000  # WRITE_DAC
    | 0x00080000  # WRITE_OWNER
    | 0x10000000  # GENERIC_ALL
    | 0x40000000  # GENERIC_WRITE
)
_READ_MASK = (
    0x00000001  # FILE_READ_DATA / FILE_LIST_DIRECTORY
    | 0x00000008  # FILE_READ_EA
    | 0x00000080  # FILE_READ_ATTRIBUTES
    | 0x10000000  # GENERIC_ALL
    | 0x80000000  # GENERIC_READ
)

_CURRENT_USER_SID: str | None = None


@dataclass(frozen=True)
class PathAcl:
    """Summary of a Windows file or directory's owner and DACL."""

    trusted_owner: bool
    others_can_read: bool
    others_can_write: bool

    @property
    def owner_only(self) -> bool:
        return self.trusted_owner and not self.others_can_read and not self.others_can_write


def _win32_apis():
    advapi32 = ctypes.WinDLL("advapi32", use_last_error=True)
    kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)

    kernel32.GetCurrentProcess.restype = ctypes.c_void_p
    kernel32.CloseHandle.argtypes = [ctypes.c_void_p]
    kernel32.CloseHandle.restype = ctypes.c_int
    kernel32.LocalFree.argtypes = [ctypes.c_void_p]
    kernel32.LocalFree.restype = ctypes.c_void_p

    advapi32.OpenProcessToken.argtypes = [ctypes.c_void_p, ctypes.c_uint32, ctypes.POINTER(ctypes.c_void_p)]
    advapi32.OpenProcessToken.restype = ctypes.c_int
    advapi32.GetTokenInformation.argtypes = [
        ctypes.c_void_p,
        ctypes.c_int,
        ctypes.c_void_p,
        ctypes.c_uint32,
        ctypes.POINTER(ctypes.c_uint32),
    ]
    advapi32.GetTokenInformation.restype = ctypes.c_int
    advapi32.ConvertSidToStringSidW.argtypes = [ctypes.c_void_p, ctypes.POINTER(ctypes.c_void_p)]
    advapi32.ConvertSidToStringSidW.restype = ctypes.c_int
    advapi32.ConvertStringSecurityDescriptorToSecurityDescriptorW.argtypes = [
        ctypes.c_wchar_p,
        ctypes.c_uint32,
        ctypes.POINTER(ctypes.c_void_p),
        ctypes.POINTER(ctypes.c_uint32),
    ]
    advapi32.ConvertStringSecurityDescriptorToSecurityDescriptorW.restype = ctypes.c_int
    advapi32.GetSecurityDescriptorDacl.argtypes = [
        ctypes.c_void_p,
        ctypes.POINTER(ctypes.c_int),
        ctypes.POINTER(ctypes.c_void_p),
        ctypes.POINTER(ctypes.c_int),
    ]
    advapi32.GetSecurityDescriptorDacl.restype = ctypes.c_int
    advapi32.SetNamedSecurityInfoW.argtypes = [
        ctypes.c_wchar_p,
        ctypes.c_int,
        ctypes.c_uint32,
        ctypes.c_void_p,
        ctypes.c_void_p,
        ctypes.c_void_p,
        ctypes.c_void_p,
    ]
    advapi32.SetNamedSecurityInfoW.restype = ctypes.c_uint32
    advapi32.GetNamedSecurityInfoW.argtypes = [
        ctypes.c_wchar_p,
        ctypes.c_int,
        ctypes.c_uint32,
        ctypes.POINTER(ctypes.c_void_p),
        ctypes.POINTER(ctypes.c_void_p),
        ctypes.POINTER(ctypes.c_void_p),
        ctypes.POINTER(ctypes.c_void_p),
        ctypes.POINTER(ctypes.c_void_p),
    ]
    advapi32.GetNamedSecurityInfoW.restype = ctypes.c_uint32
    advapi32.GetAclInformation.argtypes = [ctypes.c_void_p, ctypes.c_void_p, ctypes.c_uint32, ctypes.c_int]
    advapi32.GetAclInformation.restype = ctypes.c_int
    advapi32.GetAce.argtypes = [ctypes.c_void_p, ctypes.c_uint32, ctypes.POINTER(ctypes.c_void_p)]
    advapi32.GetAce.restype = ctypes.c_int
    return advapi32, kernel32


def _sid_to_string(advapi32, kernel32, psid: int | ctypes.c_void_p) -> str:
    ptr = ctypes.c_void_p()
    if not advapi32.ConvertSidToStringSidW(psid, ctypes.byref(ptr)):
        raise OSError(ctypes.get_last_error(), "ConvertSidToStringSidW failed")
    try:
        return ctypes.wstring_at(ptr.value)
    finally:
        kernel32.LocalFree(ptr)


def current_user_sid() -> str:
    """String SID (S-1-5-21-...) of the user running this Python process."""
    global _CURRENT_USER_SID
    if _CURRENT_USER_SID is not None:
        return _CURRENT_USER_SID
    advapi32, kernel32 = _win32_apis()
    token = ctypes.c_void_p()
    if not advapi32.OpenProcessToken(kernel32.GetCurrentProcess(), _TOKEN_QUERY, ctypes.byref(token)):
        raise OSError(ctypes.get_last_error(), "OpenProcessToken failed")
    try:
        needed = ctypes.c_uint32(0)
        advapi32.GetTokenInformation(token, _TOKEN_USER, None, 0, ctypes.byref(needed))
        buf = ctypes.create_string_buffer(needed.value)
        if not advapi32.GetTokenInformation(token, _TOKEN_USER, buf, needed.value, ctypes.byref(needed)):
            raise OSError(ctypes.get_last_error(), "GetTokenInformation(TokenUser) failed")
        psid = ctypes.c_void_p.from_buffer(buf).value
        _CURRENT_USER_SID = _sid_to_string(advapi32, kernel32, psid)
        return _CURRENT_USER_SID
    finally:
        kernel32.CloseHandle(token)


def set_path_sddl(path: str | Path, sddl: str) -> None:
    """Replace `path`'s DACL with the protected DACL encoded by `sddl`."""
    if sys.platform != "win32":
        return
    advapi32, kernel32 = _win32_apis()
    sd = ctypes.c_void_p()
    if not advapi32.ConvertStringSecurityDescriptorToSecurityDescriptorW(
        sddl, _SDDL_REVISION_1, ctypes.byref(sd), None
    ):
        raise OSError(ctypes.get_last_error(), f"invalid SDDL: {sddl}")
    try:
        present = ctypes.c_int(0)
        defaulted = ctypes.c_int(0)
        dacl = ctypes.c_void_p()
        if not advapi32.GetSecurityDescriptorDacl(
            sd, ctypes.byref(present), ctypes.byref(dacl), ctypes.byref(defaulted)
        ):
            raise OSError(ctypes.get_last_error(), "GetSecurityDescriptorDacl failed")
        err = advapi32.SetNamedSecurityInfoW(
            str(path),
            _SE_FILE_OBJECT,
            _DACL_SECURITY_INFORMATION | _PROTECTED_DACL_SECURITY_INFORMATION,
            None,
            None,
            dacl,
            None,
        )
        if err != 0:
            raise OSError(err, f"SetNamedSecurityInfoW failed on {path} (error {err})")
    finally:
        kernel32.LocalFree(sd)


def restrict_path_to_owner(path: str | Path) -> None:
    """Apply a protected owner-only DACL (equivalent to POSIX 0700 / 0600)."""
    if sys.platform != "win32":
        return
    p = Path(path)
    sid = current_user_sid()
    inherit = "OICI" if p.is_dir() else ""
    set_path_sddl(p, f"D:P(A;{inherit};FA;;;{sid})")


def inspect_path_acl(path: str | Path) -> PathAcl:
    """Inspect `path`'s Windows owner and DACL to check whether non-trusted
    principals can read or write it."""
    advapi32, kernel32 = _win32_apis()
    owner_sid = ctypes.c_void_p()
    dacl = ctypes.c_void_p()
    sd = ctypes.c_void_p()
    err = advapi32.GetNamedSecurityInfoW(
        str(path),
        _SE_FILE_OBJECT,
        _OWNER_SECURITY_INFORMATION | _DACL_SECURITY_INFORMATION,
        ctypes.byref(owner_sid),
        None,
        ctypes.byref(dacl),
        None,
        ctypes.byref(sd),
    )
    if err != 0:
        raise OSError(err, f"GetNamedSecurityInfoW failed on {path} (error {err})")
    try:
        user_sid = current_user_sid()
        trusted_sids = _SYSTEM_TRUSTED_SIDS | {user_sid}
        owner = _sid_to_string(advapi32, kernel32, owner_sid) if owner_sid.value else ""
        trusted_owner = owner in trusted_sids
        if trusted_owner:
            trusted_sids = trusted_sids | _OWNER_PLACEHOLDER_SIDS
        if not dacl.value:
            # A NULL DACL grants Everyone full access.
            return PathAcl(trusted_owner=trusted_owner, others_can_read=True, others_can_write=True)

        class _AclSizeInfo(ctypes.Structure):
            _fields_ = [
                ("AceCount", ctypes.c_uint32),
                ("AclBytesInUse", ctypes.c_uint32),
                ("AclBytesFree", ctypes.c_uint32),
            ]

        class _AceHeader(ctypes.Structure):
            _fields_ = [
                ("AceType", ctypes.c_ubyte),
                ("AceFlags", ctypes.c_ubyte),
                ("AceSize", ctypes.c_uint16),
            ]

        info = _AclSizeInfo()
        if not advapi32.GetAclInformation(dacl, ctypes.byref(info), ctypes.sizeof(info), _ACL_SIZE_INFORMATION):
            raise OSError(ctypes.get_last_error(), "GetAclInformation failed")

        others_read = False
        others_write = False
        for i in range(info.AceCount):
            ace_ptr = ctypes.c_void_p()
            if not advapi32.GetAce(dacl, i, ctypes.byref(ace_ptr)):
                raise OSError(ctypes.get_last_error(), "GetAce failed")
            hdr = _AceHeader.from_address(ace_ptr.value)
            if hdr.AceType != _ACCESS_ALLOWED_ACE_TYPE or (hdr.AceFlags & _INHERIT_ONLY_ACE):
                continue
            mask = ctypes.c_uint32.from_address(ace_ptr.value + 4).value
            sid = _sid_to_string(advapi32, kernel32, ace_ptr.value + 8)
            if sid not in trusted_sids:
                if mask & _WRITE_MASK:
                    others_write = True
                if mask & _READ_MASK:
                    others_read = True
        return PathAcl(
            trusted_owner=trusted_owner,
            others_can_read=others_read,
            others_can_write=others_write,
        )
    finally:
        kernel32.LocalFree(sd)


def ensure_dpi_aware() -> None:
    """Put the process in per-monitor DPI-aware mode (once).

    Display rects, cursor positions and mouse injection then all share the
    same physical virtual-screen pixel space instead of being virtualized by
    Windows at non-100% scaling.
    """
    global _DPI_AWARE
    if _DPI_AWARE or sys.platform != "win32":
        return
    user32 = ctypes.WinDLL("user32", use_last_error=True)
    # Windows 10 1703+ supports per-monitor awareness v2.
    set_context = getattr(user32, "SetProcessDpiAwarenessContext", None)
    if set_context and set_context(ctypes.c_void_p(-4)):
        _DPI_AWARE = True
        return

    # Earlier builds support v1. If the host already set a DPI mode, Windows
    # rejects changes. Verify that the current mode still gives physical pixels.
    shcore = ctypes.WinDLL("shcore", use_last_error=True)
    per_monitor = 2
    if shcore.SetProcessDpiAwareness(per_monitor) != 0:
        current = ctypes.c_int()
        if shcore.GetProcessDpiAwareness(None, ctypes.byref(current)) != 0 or current.value != per_monitor:
            raise RuntimeError("Per-monitor DPI awareness unavailable. Run Freefall in a fresh Python process.")
    _DPI_AWARE = True
