"""Run from the repo root after building pinara. Requires Python 3 and Paramiko."""
import os
import socket
import subprocess
import tempfile
import threading
from pathlib import Path

import paramiko


class Server(paramiko.ServerInterface):
    def __init__(self):
        self.started = threading.Event()
        self.pty = False

    def get_allowed_auths(self, username):
        return "publickey,password"

    def check_auth_password(self, username, password):
        if username == "fixture" and password == "fixture password":
            return paramiko.AUTH_SUCCESSFUL
        return paramiko.AUTH_FAILED

    def check_auth_publickey(self, username, key):
        if username == "fixture" and key == user_key:
            return paramiko.AUTH_SUCCESSFUL
        return paramiko.AUTH_FAILED

    def check_channel_request(self, kind, chanid):
        return paramiko.OPEN_SUCCEEDED if kind == "session" else paramiko.OPEN_FAILED_ADMINISTRATIVELY_PROHIBITED

    def check_channel_pty_request(self, channel, term, width, height, pixelwidth, pixelheight, modes):
        self.pty = True
        return True

    def check_channel_exec_request(self, channel, command):
        if command.startswith(b"exec python3 -I -c " if self.pty else b"python3 -I -c "):
            self.started.set()
            return True
        return False


def serve(listener):
    while True:
        try:
            client, _ = listener.accept()
        except OSError:
            if listener.fileno() == -1:
                return
            raise
        with paramiko.Transport(client) as transport:
            transport.add_server_key(host_key)
            server = Server()
            try:
                transport.start_server(server=server)
            except (ConnectionResetError, EOFError):
                # The first handshake deliberately rejects the host key.
                continue
            channel = transport.accept(10)
            if channel is None or not server.started.wait(10):
                continue
            if server.pty:
                channel.send_exit_status(43)
                channel.close()
                transport.join(5)
                continue
            channel.settimeout(10)
            while channel.recv(65536):
                pass
            channel.sendall(b'{"path":"/fixture","entries":[]}')
            channel.send_exit_status(0)
            channel.close()
            transport.join(5)


host_key = paramiko.RSAKey.generate(2048)
user_key = paramiko.RSAKey.generate(2048)
with tempfile.TemporaryDirectory() as tmp, socket.socket() as listener:
    listener.bind(("127.0.0.1", 0))
    listener.listen()
    threading.Thread(target=serve, args=(listener,), daemon=True).start()
    config = Path(tmp) / "config"
    key = Path(tmp) / "encrypted key"
    automatic = Path(tmp) / "automatic"
    for path, password in [(key, "fixture passphrase"), (automatic, None)]:
        user_key.write_private_key_file(str(path), password=password)
        if os.name == "nt":
            owner = subprocess.check_output(["whoami"], text=True).strip()
            subprocess.run(["icacls", str(path), "/inheritance:r", "/grant:r", f"{owner}:F"], check=True)
        else:
            path.chmod(0o600)
    config.write_text(
        "Host pinara-auto\n"
        f'  IdentityFile "{automatic.as_posix()}"\n'
        "Host pinara-loopback pinara-auto\n"
        "  HostName 127.0.0.1\n"
        "  User fixture\n"
        f"  Port {listener.getsockname()[1]}\n"
        "  IdentityAgent none\n"
        "  GlobalKnownHostsFile none\n"
        f'  UserKnownHostsFile "{Path(tmp).as_posix()}/known_hosts"\n',
        encoding="utf-8",
    )
    helper = Path("target/debug/pinara.exe" if os.name == "nt" else "target/debug/pinara").resolve(strict=True)
    env = dict(os.environ, PINARA_SSH_TEST_HELPER=str(helper),
               PINARA_SSH_TEST_CONFIG=str(config), PINARA_SSH_TEST_KEY=str(key))
    subprocess.run(["cargo", "test", "--locked", "--offline", "-p", "pinara-engine",
                    "--lib", "ssh_askpass_loopback", "--", "--ignored"], env=env, check=True)
