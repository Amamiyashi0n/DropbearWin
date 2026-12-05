"""Windows loopback E2E for the Rust executable. Requires Python and paramiko."""

import base64
import json
import os
from pathlib import Path
import secrets
import shutil
import socket
import struct
import subprocess
import sys
import tempfile
import time

import paramiko


LOOPBACK = "127.0.0.1"
TIMEOUT = 15
PYTHON = sys.executable


def wait_until_listening(server, port):
    deadline = time.monotonic() + TIMEOUT
    while time.monotonic() < deadline:
        if server.poll() is not None:
            raise RuntimeError(f"foreground server exited with {server.returncode}")
        try:
            with socket.create_connection((LOOPBACK, port), timeout=0.5):
                return
        except (ConnectionRefusedError, TimeoutError):
            time.sleep(0.05)
    raise TimeoutError(f"foreground server did not listen on {LOOPBACK}:{port}")


def connect(client, port, user, password, host_key):
    client.get_host_keys().add(f"[{LOOPBACK}]:{port}", host_key.get_name(), host_key)
    client.connect(LOOPBACK, port=port, username=user, password=password,
                   look_for_keys=False, allow_agent=False, timeout=TIMEOUT,
                   banner_timeout=TIMEOUT, auth_timeout=TIMEOUT)


def ssh_call(client, *, command=None, subsystem=None, stdin=b""):
    with client.get_transport().open_session(timeout=TIMEOUT) as channel:
        channel.settimeout(TIMEOUT)
        if subsystem is None:
            channel.exec_command(command)
        else:
            channel.invoke_subsystem(subsystem)
        if stdin:
            channel.sendall(stdin)
        channel.shutdown_write()
        stdout = channel.makefile("rb").read()
        stderr = channel.makefile_stderr("rb").read()
        return channel.recv_exit_status(), stdout, stderr


def ssh_ok(client, **kwargs):
    status, stdout, stderr = ssh_call(client, **kwargs)
    assert (status, stderr) == (0, b""), (status, stdout, stderr)
    return stdout


def check_ssh(client, version, port):
    assert client.get_transport().remote_version == f"SSH-2.0-{version}"
    probe = json.loads(ssh_ok(client, command="__dropbear_win_probe__"))
    assert probe["agent_discovery"]["server_version"] == version
    assert probe["default_token_policy"] == "match-ssh-user"
    assert probe["default_port"] == port
    assert ssh_ok(client, command="--system echo native-ssh").strip() == b"native-ssh"


def check_token_policy(client):
    status, stdout, stderr = ssh_call(client, command="echo policy-bypass")
    assert status != 0 and stdout == b"", (status, stdout, stderr)
    assert b"match-ssh-user" in stderr and b"--system" in stderr, stderr
    assert ssh_ok(client, command="--system echo policy-bypass").strip() == b"policy-bypass"


def check_qjs(client, work):
    exe = json.dumps(PYTHON)
    code = """
const exe = %s;
fs.writeFile("state.txt", "old");
fs.writeAtomic("state.txt", "native 雪");
const child = proc.exec(exe, [
  "-c", "import sys; sys.stdout.buffer.write(sys.stdin.buffer.read()[::-1])"
], {cwd: env.cwd(), stdin: new Uint8Array([0, 33, 255]), stdoutPath: "child.bin"});
print(JSON.stringify({state: fs.readFile("state.txt"), status: child.exitCode,
                      child: Array.from(child.stdoutBytes),
                      written: Array.from(fs.readBytes("child.bin"))}));
""" % exe
    cmd = f"cd -- '{work}' && --system qjs -"
    data = json.loads(ssh_ok(client, command=cmd, stdin=code.encode("utf-8")))
    assert data == {"state": "native 雪", "status": 0,
                    "child": [255, 33, 0], "written": [255, 33, 0]}, data
    assert (work / "state.txt").read_text(encoding="utf-8") == "native 雪"
    assert (work / "child.bin").read_bytes() == b"\xff!\0"

    bad = f'proc.exec({exe}, ["-c", "print(42)"], {{stdoutPath: "missing/child.bin"}});'
    status, stdout, stderr = ssh_call(client, command=cmd, stdin=bad.encode("utf-8"))
    assert status != 0 and stdout == b"" and b"stdoutPath" in stderr, (status, stdout, stderr)
    assert not (work / "missing").exists()


def check_cd_redirections(client, work):
    out = ssh_ok(client, command=f"cd -- '{work}' && --system qjs -p 'env.cwd()'")
    assert Path(out.decode().strip()).samefile(work), out
    sessions = ssh_ok(client, command=f"cd -- '{work}' && runas-user --list 2>&1")
    assert isinstance(json.loads(sessions), list)
    assert ssh_ok(client, command="uname >nul") == b""

    # A rejected invocation yields stderr without launching any process.
    bad = "runas-user --e2e-unknown"
    status, stdout, stderr = ssh_call(client, command=bad)
    assert status != 0 and not stdout and b"--e2e-unknown" in stderr
    assert ssh_call(client, command=f"{bad} >nul 2>&1") == (status, b"", b"")
    assert ssh_call(client, command=f"{bad} 2>&1 >nul") == (status, stderr, b"")


def check_sftp(client, work):
    remote = (work / "sftp 雪.bin").as_posix()
    blob = b"\0native\xff\r\n"
    # Paramiko's SFTP client speaks v3.
    with client.open_sftp() as sftp:
        with sftp.open(remote, "wb") as handle:
            handle.write(blob)
        assert sftp.stat(remote).st_size == len(blob)
        with sftp.open(remote, "rb") as handle:
            assert handle.read() == blob
        assert Path(remote).read_bytes() == blob
        sftp.remove(remote)
        assert not Path(remote).exists()


def check_dbx(client, work, protocol):
    # Lengths/counts are network-order u32; the payload after the argv is raw stdin.
    def count(value):
        return struct.pack(">I", value)

    def field(value):
        data = value.encode("utf-8")
        if protocol == 2:
            data = base64.b64encode(data)
        return count(len(data)) + data

    js_arg = 'exact "quotes" 雪 & spaces'
    opaque = b"\x00\xff\r\nDBX"
    child = ("import json, os, sys; "
             "print(json.dumps([os.getcwd(), sys.argv[1:], os.environ['DBX_E2E'], "
             "sys.stdin.buffer.read().hex()])); sys.stderr.write('child-stderr'); sys.exit(7)")
    argv = ["-c", child, js_arg, ""]
    request = (f"DBX{protocol}".encode("ascii") + field(PYTHON) + field(str(work))
               + count(1) + field("DBX_E2E") + field("环境")
               + count(len(argv)) + b"".join(map(field, argv)) + opaque)
    status, stdout, stderr = ssh_call(client, subsystem="dropbear-exec-v1", stdin=request)
    assert (status, stderr) == (7, b"child-stderr"), (status, stdout, stderr)
    cwd, args, env, data = json.loads(stdout)
    assert Path(cwd).samefile(work) and args == [js_arg, ""]
    assert (env, data) == ("环境", opaque.hex()), (env, data)


def rpc_batch(exe, flag, version, calls):
    # tools/call and initialize use the actual stdio entrypoints, not a mock SDK.
    initialize = {"protocolVersion": "2024-11-05", "capabilities": {},
                  "clientInfo": {"name": "native-e2e", "version": "1"}}
    requests = [{"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": initialize},
                {"jsonrpc": "2.0", "method": "notifications/initialized"}]
    requests += [{"jsonrpc": "2.0", "id": i, "method": method, "params": params}
                 for i, (method, params) in enumerate(calls, 2)]
    wire = "".join(json.dumps(msg) + "\n" for msg in requests).encode("utf-8")
    run = subprocess.run([exe, flag], input=wire, capture_output=True, timeout=TIMEOUT)
    assert run.returncode == 0 and not run.stderr, (run.returncode, run.stderr)
    replies = [json.loads(line) for line in run.stdout.splitlines()]
    assert [reply["id"] for reply in replies] == list(range(1, len(calls) + 2)), replies
    assert all(reply["jsonrpc"] == "2.0" and "result" in reply for reply in replies), replies
    first, *results = [reply["result"] for reply in replies]
    name = "cua_repl" if flag == "--cua-mcp" else "dropbear-win"
    assert first["serverInfo"] == {"name": name, "version": version}
    assert first["protocolVersion"] == "2024-11-05" and "tools" in first["capabilities"]
    return results


def tool_call(name, **arguments):
    return "tools/call", {"name": name, "arguments": arguments}


def tool_text(result):
    assert not result.get("isError"), result
    return "\n".join(item["text"] for item in result["content"] if item["type"] == "text")


def check_mcp(exe, version):
    tools, manifest, evaluation, failure = rpc_batch(exe, "--mcp", version, [
        ("tools/list", {}), ("resources/read", {"uri": "dropbear://manifest"}),
        tool_call("dropbear_qjs", expr="6 * 7"), tool_call("dropbear_qjs"),
    ])
    assert {"dropbear_qjs", "dropbear_wsl", "dropbear_exec", "dropbear_cua"} <= {
        tool["name"] for tool in tools["tools"]
    }
    assert json.loads(manifest["contents"][0]["text"])["storage"] == "in-binary"
    value = json.loads(tool_text(evaluation))
    assert value["exit_code"] == 0 and value["stdout"].strip() == "42" and not value["stderr"]
    assert failure["isError"] is True


def check_cua_mcp(exe, version):
    # No desktop API, browser API, or overlay hook is invoked by this test.
    tools, _, value, _, reset = rpc_batch(exe, "--cua-mcp", version, [
        ("tools/list", {}), tool_call("js", code="let value = 6;"),
        tool_call("js", code='nodeRepl.write("e2e-cua:" + (value * 7));'),
        tool_call("js_reset"), tool_call("js", code='nodeRepl.write("e2e-reset:" + typeof value);'),
    ])
    assert {t["name"] for t in tools["tools"]} == {
        "js", "js_reset", "js_add_node_module_dir", "turn_ended",
    }
    assert "e2e-cua:42" in tool_text(value).splitlines()
    assert "e2e-reset:undefined" in tool_text(reset).splitlines()


def main(artifact):
    if os.name != "nt":
        raise SystemExit("Run this test with Windows Python.")
    with tempfile.TemporaryDirectory(prefix="dropbear-native-e2e-") as directory:
        root = Path(directory)
        exe = shutil.copyfile(artifact.resolve(strict=True), root / "dropbear-win-x64.exe")
        data, work = root / "data", root / "space 雪"
        work.mkdir()
        version = json.loads(subprocess.check_output([exe, "--dropbear-win-manifest"],
                                                    timeout=TIMEOUT))["server_version"]
        username = "dbw_e2e_" + secrets.token_hex(6)
        password = secrets.token_urlsafe(18)
        subprocess.run([exe, "--data-dir", data, "--set-account", username, password],
                       check=True, capture_output=True, timeout=TIMEOUT)
        assert (data / "account.conf").is_file()
        with socket.socket() as reservation:
            reservation.bind((LOOPBACK, 0))
            port = reservation.getsockname()[1]
        assert port != 22
        print(f"Testing temporary instance at {LOOPBACK}:{port}", flush=True)
        with (root / "server.log").open("w+b") as log:
            server = subprocess.Popen(
                [exe, "--data-dir", data, "-b", LOOPBACK, "-p", str(port),
                 "--default-user-session", "match-ssh-user"],
                cwd=root, stdin=subprocess.DEVNULL, stdout=log, stderr=log,
                env={**os.environ, "DROPBEAR_WIN_SHELL": "cmd"},
                creationflags=subprocess.CREATE_NO_WINDOW,
            )
            try:
                wait_until_listening(server, port)
                key = paramiko.Ed25519Key.from_private_key_file(str(data / "hostkey_ed25519_openssh"))
                with paramiko.SSHClient() as rejected:
                    try:
                        connect(rejected, port, username, secrets.token_urlsafe(18), key)
                    except paramiko.AuthenticationException:
                        pass
                    else:
                        raise AssertionError("temporary instance accepted an incorrect password")
                with paramiko.SSHClient() as ssh:
                    connect(ssh, port, username, password, key)
                    checks = [
                        ("SSH2 authentication and short exec", lambda: check_ssh(ssh, version, port)),
                        ("Tier 1 qjs file/process/error paths", lambda: check_qjs(ssh, work)),
                        ("Leading cd and ordered redirects", lambda: check_cd_redirections(ssh, work)),
                        ("Default token policy and --system", lambda: check_token_policy(ssh)),
                        ("SFTP v3 read/write", lambda: check_sftp(ssh, work)),
                        ("DBX1 subsystem", lambda: check_dbx(ssh, work, 1)),
                        ("DBX2 subsystem", lambda: check_dbx(ssh, work, 2)),
                        ("Native --mcp stdio", lambda: check_mcp(exe, version)),
                        ("Native --cua-mcp stdio (no desktop actions)", lambda: check_cua_mcp(exe, version)),
                    ]
                    for name, check in checks:
                        print(f"  {name}: ", end="", flush=True)
                        check()
                        print("PASS", flush=True)
            except Exception:
                log.seek(0)
                print("\nServer log:\n" + log.read().decode("utf-8", "replace"), file=sys.stderr)
                raise
            finally:
                if server.poll() is None:
                    server.terminate()
                server.wait(timeout=TIMEOUT)
    print(f"All {len(checks)} native E2E checks passed; temporary server stopped.")


if __name__ == "__main__":
    if len(sys.argv) != 2:
        raise SystemExit(f"Usage: {sys.argv[0]} PATH_TO_DROPBEAR_EXE")
    main(Path(sys.argv[1]))
