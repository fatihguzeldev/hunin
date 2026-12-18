"""install the exact php and xdebug pair used by the recording tests."""

import hashlib
import os
from pathlib import Path
import subprocess
import sys
import tempfile


def run(*command):
    subprocess.run(command, check=True)


def fetch(url, sha256):
    archive = url.rsplit("/", 1)[1]
    run("curl", "-fsSL", "--retry", "3", "--max-time", "180", "-o", archive, url)
    if hashlib.sha256(Path(archive).read_bytes()).hexdigest() != sha256:
        raise SystemExit(f"checksum mismatch for {archive}")
    return archive


def windows(root):
    archive = fetch(
        "https://downloads.php.net/~windows/releases/archives/php-8.5.4-nts-Win32-vs17-x64.zip",
        "42ac025dbcbd0692d8cf873590653534c5e6b96fedc0a51adb9db6d8a95a977a",
    )
    run("tar", "-xf", archive)
    extension = fetch(
        "https://xdebug.org/files/php_xdebug-3.5.3-8.5-nts-vs17-x86_64.dll",
        "0a0d52bf276dad7e5f90ac30a5110b3119d291b20c118be0cb7f5752064f1811",
    )
    return root / "php.exe", root / extension


def unix(root):
    php = fetch(
        "https://www.php.net/distributions/php-8.5.4.tar.xz",
        "c1569f1f543f6b025c583cdc0e730e5c5833c603618613f1aa8e75d1524b8c91",
    )
    xdebug = fetch(
        "https://xdebug.org/files/xdebug-3.5.3.tgz",
        "f073de91bea046106abf4d6071c963ea71e58571df6ce58948ceca89d121cb2d",
    )
    for archive in (php, xdebug):
        run("tar", "-xf", archive)
    os.chdir(root / "php-8.5.4")
    os.environ["CFLAGS"] = "-O1 -g0"
    run(
        "./configure",
        f"--prefix={root}",
        "--disable-all",
        "--disable-cgi",
        "--disable-phpdbg",
        "--enable-cli",
        "--enable-tokenizer",
        "--enable-filter",
        "--enable-ctype",
        "--without-pear",
    )
    run("make", "-j4")
    run("make", "install")
    os.chdir(root / "xdebug-3.5.3")
    run(root / "bin/phpize")
    run("./configure", f"--with-php-config={root}/bin/php-config")
    run("make", "-j4")
    return root / "bin/php", Path.cwd() / "modules/xdebug.so"


root = Path(tempfile.mkdtemp(dir=os.environ["RUNNER_TEMP"]))
os.chdir(root)
php, extension = windows(root) if sys.platform == "win32" else unix(root)
run(
    php,
    "-n",
    "-d",
    f"zend_extension={extension}",
    "-r",
    'exit(PHP_VERSION === "8.5.4" && phpversion("xdebug") === "3.5.3" ? 0 : 1);',
)
with open(os.environ["GITHUB_ENV"], "a", encoding="utf-8") as env:
    print(f"HUNIN_PHP={php}", f"HUNIN_XDEBUG={extension}", sep="\n", file=env)
with open(os.environ["GITHUB_PATH"], "a", encoding="utf-8") as path:
    print(php.parent, file=path)
