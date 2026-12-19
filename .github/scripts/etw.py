"""enable the runner's assigned profiling right for this test process tree only."""

import subprocess
import sys

import win32api
import win32con
import win32security


token = win32security.OpenProcessToken(
    win32api.GetCurrentProcess(), win32con.TOKEN_ADJUST_PRIVILEGES | win32con.TOKEN_QUERY
)
profile = win32security.LookupPrivilegeValue(None, "SeSystemProfilePrivilege")
win32security.AdjustTokenPrivileges(token, False, [(profile, win32con.SE_PRIVILEGE_ENABLED)])
if win32api.GetLastError():
    raise SystemExit("this runner lacks the system profiling right required by etw")
raise SystemExit(subprocess.call([sys.executable, "scripts/test.py", sys.argv[1]]))
