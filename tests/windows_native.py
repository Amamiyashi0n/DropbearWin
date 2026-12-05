"""Native Windows regression: python windows_native.py path/to/dropbearmulti.exe.

Requires Paramiko on the build machine only. Creates disposable local accounts
and servers bound to 127.0.0.1, never reuses the deployment account directory.
"""
import hashlib
import json
import os
import re
from pathlib import Path
import secrets
import shutil
import socket
import subprocess
import sys
import tempfile
import time

import paramiko

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "tools"))
from windows_exec import encode_request


def execute(client, command):
    channel = client.get_transport().open_session(timeout=15)
    channel.settimeout(20)
    channel.exec_command(command)
    channel.shutdown_write()
    output = channel.makefile("rb").read()
    error = channel.makefile_stderr("rb").read()
    status = channel.recv_exit_status()
    channel.close()
    return output, error, status


def check_system_queries(client):
    def query(command):
        out, err, status = execute(client, command)
        assert status == 0 and not err, (command, out, err, status)
        return out.decode("utf-8").strip()

    assert query("uname") == query("uname --kernel-name") == "Windows_NT"
    host = query("uname -n")
    release = query("uname -r")
    build = query("uname -v")
    machine = query("uname --machine")
    assert host and re.fullmatch(r"\d+\.\d+", release) and build.isdecimal()
    assert machine in {"x86_64", "i686", "aarch64", "arm", "unknown"}
    assert query("  uname\t-rm  ") == f"{release} {machine}"
    assert query("uname -a") == f"Windows_NT {host} {release} {build} {machine} Windows"
    assert query("uname --help").startswith("Usage: uname")
    out, err, status = execute(client, "uname -z")
    assert status == 2 and not out and b"Usage: uname" in err, (out, err, status)
    summary = query("sysinfo")
    assert host in summary and f"Windows NT {release} build {build}" in summary
    assert all(field in summary for field in ("Binary:", "CPU:", "Memory:", "Disk (cwd):"))
    assert "logical processors" in query("cpuinfo")
    memory = query("meminfo")
    assert "Memory:" in memory and "CPU:" not in memory
    assert "Disk (cwd):" in query("diskinfo")


def check_system_query_shell_fallback(client, backend):
    # Compounds belong to the configured shell, including names defined by it.
    command = "uname -a & echo fallback & exit /b 0" if backend == "cmd" else (
        "function uname { 'shell function' }; uname -a; Write-Output fallback")
    out, _, status = execute(client, command)
    assert status == 0 and b"fallback" in out, (out, status)


def run(executable, backend):
    with tempfile.TemporaryDirectory(prefix="dropbear-agent-") as directory:
        directory = Path(directory)
        password = secrets.token_hex(16)
        salt = secrets.token_bytes(32)
        digest = hashlib.pbkdf2_hmac("sha256", password.encode(), salt, 100000)
        (directory / "account.conf").write_text(
            f"agent\npbkdf2-sha256$100000${salt.hex()}${digest.hex()}\n")
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            port = sock.getsockname()[1]
        env = dict(os.environ, DROPBEAR_WIN_DATA_DIR=str(directory),
                   DROPBEAR_WIN_ACCOUNT_FILE=str(directory / "account.conf"),
                   DROPBEAR_WIN_SHELL=backend)
        with open(directory / "server.log", "wb") as log:
            server = subprocess.Popen([executable, "-p", f"127.0.0.1:{port}"],
                                      env=env, stdin=subprocess.DEVNULL, stdout=log, stderr=log)
            client = paramiko.SSHClient()
            client.set_missing_host_key_policy(paramiko.AutoAddPolicy())
            try:
                for attempt in range(60):
                    try:
                        client.connect("127.0.0.1", port=port, username="agent",
                                       password=password, look_for_keys=False,
                                       allow_agent=False, timeout=2)
                        break
                    except (OSError, paramiko.SSHException):
                        if server.poll() is not None:
                            raise RuntimeError("server exited")
                        time.sleep(.1)
                else:
                    raise RuntimeError("server startup timed out")
                assert " skill-mcp=__dropbear_win_manifest__" in client.get_transport().remote_version
                discovery = client.get_transport().get_banner()
                assert discovery and b"DropbearWin Agent discovery" in discovery, discovery
                manifest_bytes, err, status = execute(client, "__dropbear_win_manifest__")
                assert status == 0 and not err, (manifest_bytes, err, status)
                manifest = json.loads(manifest_bytes)
                for command, key, filename in (
                    ("__dropbear_win_skill__", "skill_sha256", "SKILL.md"),
                    ("__dropbear_win_mcp__", "mcp_sha256", "mcp.json")):
                    content, err, status = execute(client, command)
                    assert status == 0 and not err, (content, err, status)
                    assert hashlib.sha256(content).hexdigest() == manifest[key]
                    with client.open_sftp() as sftp:
                        with sftp.file(str(directory / filename).replace("\\", "/"), "rb") as f:
                            assert f.read() == content
                first_snapshot = None
                for pty in (False, True):
                    welcome = client.get_transport().open_session(timeout=15)
                    welcome.settimeout(15)
                    if pty:
                        welcome.get_pty(term="xterm")
                    welcome.invoke_shell()
                    banner = b""
                    while b"Raw mode:" not in banner:
                        chunk = welcome.recv(4096)
                        assert chunk, banner
                        banner += chunk
                        assert len(banner) < 16384, banner
                    assert b"Welcome to Dropbear for Windows" in banner, banner
                    for field in (b"Host:", b"System:", b"SSH user:", b"Windows user:",
                                  b"Access token:", b"Session ID:", b"Command rule:",
                                  b"Agent guide:",
                                  b"Desktop GUI:", b"Permission switch:", b"Session target:",
                                  b"Shell:", b"Working dir:", b"Snapshot:", b"Disk (cwd):"):
                        assert field in banner, (field, banner)
                    assert b"Dropbear authentication only; NOT a Windows account" in banner, banner
                    cpu = re.search(rb"([\d.]+)% busy", banner)
                    assert cpu and 0 <= float(cpu[1]) <= 100, banner
                    assert re.search(rb"Memory: +[\d.]+ / [\d.]+ GiB used", banner), banner
                    assert re.search(rb"Disk \(cwd\): +[\d.]+ / [\d.]+ GiB used", banner), banner
                    snapshot = banner.split(b" Snapshot:", 1)[1].split(b"-----", 1)[0]
                    if first_snapshot is None:
                        first_snapshot = snapshot
                        time.sleep(1.1)
                    else:
                        assert snapshot != first_snapshot, "new shell reused stale login resources"
                    welcome.close()
                out, err, status = execute(client, "__dropbear_win_probe__")
                probe = json.loads(out)
                assert status == 0 and not err and probe["shell"] == backend, (out, err, status)
                assert probe["version"] == 2 and probe["agent_context_version"] == 1
                assert probe["default_port"] == 22
                assert probe["ssh_auth_user"] == "agent" and probe["windows_user"]
                assert probe["agent_guide_command"] == "__dropbear_win_guide__"
                assert probe["desktop_launch"]["arbitrary_session"] is True
                assert probe["desktop_launch"]["creates_login"] is False
                assert probe["server_executable"]
                assert probe["exec_subsystem"] == "dropbear-exec-v1"
                assert probe["control_encoding"] == "base64"
                assert probe["exec_protocols"] == [1, 2] and probe["exec_protocol_default"] == 2
                assert probe["system_query_commands"] == ["uname", "sysinfo", "cpuinfo", "meminfo", "diskinfo"]
                check_system_queries(client)
                check_system_query_shell_fallback(client, backend)
                guide, err, status = execute(client, "__dropbear_win_guide__")
                assert status == 0 and not err, (guide, err, status)
                for text in (b"name: dropbear-win-agent-context", b"Authoritative connection",
                             b"__dropbear_win_probe__", b"Effective Windows identity:",
                             b"Never infer Windows privileges", b"--expect-user USER"):
                    assert text in guide, (text, guide)
                if backend == "cmd":
                    quoted_program = directory / "quoted command.exe"
                    shutil.copyfile(Path(os.environ["SystemRoot"]) / "System32" / "cmd.exe", quoted_program)
                    command = f'"{quoted_program}" /d /c "echo quoted&exit /b 7"'
                    out, err, status = execute(client, command)
                    assert b"quoted" in out and status == 7, (out, err, status)
                    out, err, status = execute(client, "echo %USER%&echo %SSH_CONNECTION%")
                    assert b"agent" in out and b"127.0.0.1" in out, (out, err, status)
                else:
                    command = "[Console]::OutputEncoding=[Text.Encoding]::UTF8; Write-Output '中文 & $literal'; exit 7"
                    out, err, status = execute(client, command)
                    assert "中文 & $literal" in out.decode("utf-8-sig") and status == 7, (out, err, status)
                script = directory / "inspect args.py"
                script.write_text(
                    "import sys,os,json,hashlib\n"
                    "data=sys.stdin.buffer.read()\n"
                    "print(json.dumps([sys.argv[1:],os.getcwd(),os.environ['DBX_TEST'],hashlib.sha256(data).hexdigest()]))\n"
                    "sys.stderr.write('separate stderr')\n"
                    "sys.exit(23)\n", encoding="utf-8")
                arguments = ["", "space argument", 'embedded"quote', "trailing\\", "中文😀",
                             "&|% !^()", "CR\rLF\nTAB\tEND", "$literal`'\\\\\"", "YWJj=="]
                env_value = "literal&中文\r\n\t%PATH%\"'\\"
                request = {"program": sys.executable, "cwd": str(directory),
                           "args": [str(script)] + arguments, "env": {"DBX_TEST": env_value}}
                data = b"DBX2\r\nYWJj==\0" + bytes(range(256)) * 1024
                for protocol in (1, 2):
                    channel = client.get_transport().open_session(timeout=15)
                    channel.settimeout(20)
                    channel.invoke_subsystem("dropbear-exec-v1")
                    payload = encode_request(request, protocol=protocol)
                    # Split lengths, UTF-8 sequences and Base64 quartets over SSH writes.
                    for offset in range(0, len(payload), 7):
                        channel.sendall(payload[offset:offset + 7])
                    channel.sendall(data)
                    channel.shutdown_write()
                    out = channel.makefile("rb").read()
                    err = channel.makefile_stderr("rb").read()
                    status = channel.recv_exit_status()
                    actual = json.loads(out)
                    assert actual == [arguments, str(directory), env_value,
                                      hashlib.sha256(data).hexdigest()], (protocol, actual)
                    assert err == b"separate stderr" and status == 23, (protocol, err, status)
                    channel.close()
                channel = client.get_transport().open_session(timeout=15)
                channel.settimeout(20)
                channel.invoke_subsystem("dropbear-exec-v1")
                channel.sendall(b"DBX2\x00\x00\x00\x04AB==")  # Noncanonical pad bits / decoded NUL.
                channel.shutdown_write()
                assert not channel.makefile("rb").read()
                assert b"invalid request" in channel.makefile_stderr("rb").read()
                assert channel.recv_exit_status() == 125
                channel.close()
                assert execute(client, "__dropbear_win_probe__")[2] == 0
                # Immediate exit after a large binary output must not truncate it.
                channel = client.get_transport().open_session(timeout=15)
                channel.settimeout(20)
                channel.invoke_subsystem("dropbear-exec-v1")
                channel.sendall(encode_request({"program": sys.executable, "args": [
                    "-c", "import sys; sys.stdout.buffer.write(bytes(range(256))*8192); sys.exit(125)"]}))
                channel.shutdown_write()
                out = channel.makefile("rb").read()
                err = channel.makefile_stderr("rb").read()
                assert len(out) == 2097152 and out == bytes(range(256)) * 8192, (len(out), err, channel.recv_exit_status())
                assert not err and channel.recv_exit_status() == 125, err
                channel.close()
                with client.open_sftp() as sftp:
                    remote = str(directory / "binary 中文.dat").replace("\\", "/")
                    data = bytes(range(256)) * 1000
                    with sftp.file(remote, "wb") as file:
                        file.write(data)
                    with sftp.file(remote, "rb") as file:
                        assert file.read() == data
                print(f"PASS {Path(executable).name} {backend}: welcome/resources (PTY and no PTY), probe, shell, environment, structured exec, binary stdin, stderr, exit status, SFTP")
            except Exception:
                log.flush()
                print((directory / "server.log").read_text(errors="replace"), file=sys.stderr)
                raise
            finally:
                client.close()
                server.terminate()
                server.wait(timeout=10)
                # Listener termination signals connection watcher threads;
                # Windows can keep their inherited log handle open briefly.
                log.close()
                for attempt in range(200):
                    try:
                        (directory / "server.log").unlink()
                        break
                    except PermissionError:
                        if attempt == 199:
                            raise
                        time.sleep(.05)


if __name__ == "__main__":
    executable = str(Path(sys.argv[1]).resolve())
    for invalid in (b"BAD!", b"DBX1", b"DBX1\xff\xff\xff\xff",
                    b"DBX1\x00\x00\x00\x01\xff", b"DBX1\x00\x00\x00\x01\x00"):
        result = subprocess.run([executable, "--dropbear-win-exec"], input=invalid,
                                capture_output=True, timeout=10)
        assert result.returncode == 125 and not result.stdout, result
    for backend in ("cmd", "powershell"):
        run(executable, backend)
