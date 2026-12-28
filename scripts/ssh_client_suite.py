#!/usr/bin/env python3
"""Loopback Akuma ssh A/B suite. Requires OpenSSH and Python cryptography.

Use --guest-port with a loopback guest SSH forward, an explicit management key
and known-hosts file, and the path of the installed client inside the guest.
QEMU user networking reaches the host loopback at 10.0.2.2 by default.
"""
import argparse
import base64
import contextlib
import hashlib
import hmac
import os
from pathlib import Path
import pwd
import re
import shlex
import shutil
import socket
import struct
import subprocess
import tempfile
import threading
import time
import uuid

from cryptography.hazmat.primitives.asymmetric import ed25519, x25519
from cryptography.hazmat.primitives.ciphers import Cipher, algorithms, modes
from cryptography.hazmat.primitives.serialization import Encoding, PublicFormat


def u32(value):
    return struct.pack(">I", value)


def ssh_string(value):
    return u32(len(value)) + value


def string_at(data, start=0):
    size = struct.unpack_from(">I", data, start)[0]
    end = start + 4 + size
    assert end <= len(data)
    return data[start + 4:end], end


def raw_public(key):
    return key.public_key().public_bytes(Encoding.Raw, PublicFormat.Raw)


def exact(sock, size):
    result = bytearray()
    while len(result) < size:
        chunk = sock.recv(size - len(result))
        if not chunk:
            raise EOFError("SSH client closed its socket")
        result.extend(chunk)
    return bytes(result)


class FakePeer:
    """Single-channel fixture for timing and flow-control cases OpenSSH hides."""

    VERSION = b"SSH-2.0-AkumaSuite"
    HOST_ALGO = b"ssh-ed25519"
    CLIENT_KEX = b"curve25519-sha256"
    STRICT_CLIENT = b"kex-strict-c-v00@openssh.com"
    STRICT_SERVER = b"kex-strict-s-v00@openssh.com"
    REMOTE = u32(7)

    def __init__(self, sock, public_key, advertise_strict=True):
        self.sock = sock
        self.public_key = public_key
        self.advertise_strict = advertise_strict
        self.host_key = ed25519.Ed25519PrivateKey.generate()
        self.in_cipher = self.out_cipher = None
        self.in_mac = self.out_mac = b""
        self.in_seq = self.out_seq = 0
        self.session_id = None
        self.strict = False
        self.rekeys = 0
        self.client_version = bytearray()
        while not self.client_version.endswith(b"\n"):
            self.client_version.extend(exact(sock, 1))
        self.client_version = bytes(self.client_version).rstrip(b"\r\n")
        self.sock.sendall(self.VERSION + b"\r\n")

    def encode(self, payload):
        block = 16 if self.out_cipher else 8
        padding = block - ((5 + len(payload)) % block)
        if padding < 4:
            padding += block
        plain = u32(1 + len(payload) + padding) + bytes([padding]) + payload + os.urandom(padding)
        wire = plain
        if self.out_cipher:
            wire = self.out_cipher.update(plain)
            wire += hmac.digest(self.out_mac, u32(self.out_seq) + plain, "sha256")
        self.out_seq = (self.out_seq + 1) & 0xffffffff
        return wire

    def send(self, payload, fragment=False):
        wire = self.encode(payload)
        if fragment:
            for byte in wire:
                self.sock.sendall(bytes([byte]))
                time.sleep(0.0003)
        else:
            self.sock.sendall(wire)

    def recv(self, expected=None):
        header = exact(self.sock, 4)
        if self.in_cipher:
            header = self.in_cipher.update(header)
        size = struct.unpack(">I", header)[0]
        assert 2 <= size <= 262144, f"invalid packet length {size}"
        body = exact(self.sock, size)
        if self.in_cipher:
            body = self.in_cipher.update(body)
            tag = exact(self.sock, 32)
            assert hmac.compare_digest(tag, hmac.digest(self.in_mac, u32(self.in_seq) + header + body, "sha256"))
        self.in_seq = (self.in_seq + 1) & 0xffffffff
        payload = body[1:-body[0]]
        if expected is not None:
            assert payload[0] == expected, f"expected SSH message {expected}, got {payload[0]}"
        return payload

    def offer(self, guess=False):
        kex = self.CLIENT_KEX
        if self.session_id is None and self.advertise_strict:
            kex += b"," + self.STRICT_SERVER
        if guess:
            kex = b"other-method@example.test," + kex
        algos = (kex, self.HOST_ALGO, b"aes128-ctr", b"aes128-ctr", b"hmac-sha2-256",
                 b"hmac-sha2-256", b"none", b"none", b"", b"")
        return b"\x14" + os.urandom(16) + b"".join(map(ssh_string, algos)) + bytes([guess]) + u32(0)

    def exchange(self, client_init=None, *, fragment=False, stall=False, guess=False,
                 in_flight=None, change_host=False):
        server_init = self.offer(guess)
        self.send(server_init, fragment)
        if guess:
            self.send(b"\x1fguessed-method-packet", fragment)
        if client_init is None:
            while True:
                client_init = self.recv()
                if client_init[0] == 20:
                    break
                assert in_flight is not None, f"expected KEXINIT, got {client_init[0]}"
                in_flight(client_init)

        initial = self.session_id is None
        if initial:
            offered, _ = string_at(client_init, 17)
            self.strict = self.advertise_strict and self.STRICT_CLIENT in offered.split(b",")
        client_public, _ = string_at(self.recv(30), 1)
        secret = x25519.X25519PrivateKey.generate()
        server_public = raw_public(secret)
        shared = secret.exchange(x25519.X25519PublicKey.from_public_bytes(client_public))
        significant = shared.lstrip(b"\0")
        if significant and significant[0] & 0x80:
            significant = b"\0" + significant
        mpint = ssh_string(significant)
        host = ed25519.Ed25519PrivateKey.generate() if change_host else self.host_key
        host_blob = ssh_string(self.HOST_ALGO) + ssh_string(raw_public(host))
        digest = hashlib.sha256(b"".join(map(ssh_string, (
            self.client_version, self.VERSION, client_init, server_init, host_blob,
            client_public, server_public,
        ))) + mpint).digest()
        if initial:
            self.session_id = digest
        sig_blob = ssh_string(self.HOST_ALGO) + ssh_string(host.sign(digest))
        self.send(b"\x1f" + b"".join(map(ssh_string, (host_blob, server_public, sig_blob))), fragment)

        if change_host:
            self.expect_eof()
            return
        if stall:
            self.recv(21)
            # The server has authenticated the transport but never sends
            # NEWKEYS. Valid transport traffic does not move the KEX deadline.
            self.sock.settimeout(0.35)
            until = time.monotonic() + 33
            while time.monotonic() < until:
                try:
                    if not self.sock.recv(1):
                        return
                    raise AssertionError("client sent data while waiting for peer NEWKEYS")
                except socket.timeout:
                    try:
                        self.send(b"\x02" + ssh_string(b"exchange still waiting"))
                    except (BrokenPipeError, ConnectionResetError):
                        return
                except ConnectionResetError:
                    return
            raise AssertionError("client did not close the stalled exchange")

        def key(letter):
            return hashlib.sha256(mpint + digest + letter + self.session_id).digest()

        # The server switches its send keys while the old receive keys are
        # still active. The fixture checks the client's opposite cutovers.
        self.send(b"\x15", fragment)
        self.out_cipher = Cipher(algorithms.AES(key(b"D")[:16]), modes.CTR(key(b"B")[:16])).encryptor()
        self.out_mac = key(b"F")
        if self.strict:
            self.out_seq = 0
        self.recv(21)
        self.in_cipher = Cipher(algorithms.AES(key(b"C")[:16]), modes.CTR(key(b"A")[:16])).decryptor()
        self.in_mac = key(b"E")
        if self.strict:
            self.in_seq = 0
        self.rekeys += not initial

    def setup(self, *, window=2**20, before_exec=None):
        self.exchange()
        self.recv(5)
        self.send(b"\x06" + ssh_string(b"ssh-userauth"))
        self.recv(50)
        self.send(b"\x33" + ssh_string(b"publickey") + b"\0")
        auth = self.recv(50)
        _, pos = string_at(auth, 1)
        _, pos = string_at(auth, pos)
        method, pos = string_at(auth, pos)
        assert method == b"publickey" and auth[pos] == 1
        algo, pos = string_at(auth, pos + 1)
        public, pos = string_at(auth, pos)
        signature, end = string_at(auth, pos)
        assert algo == self.HOST_ALGO and end == len(auth) and public == self.public_key
        sig_name, sig_start = string_at(signature)
        sig, sig_end = string_at(signature, sig_start)
        assert sig_name == self.HOST_ALGO and sig_end == len(signature)
        host_algo, key_start = string_at(public)
        key, _ = string_at(public, key_start)
        assert host_algo == self.HOST_ALGO
        ed25519.Ed25519PublicKey.from_public_bytes(key).verify(sig, ssh_string(self.session_id) + auth[:pos])
        self.send(b"\x34")
        self.recv(90)
        self.send(b"\x5b" + u32(0) + self.REMOTE + u32(window) + u32(16384))
        self.recv(98)
        if before_exec:
            before_exec()
        self.send(b"\x63" + u32(0))

    def send_data(self, data):
        self.send(b"\x5e" + u32(0) + ssh_string(data))

    def collect_input(self, prefix=b""):
        received = bytearray(prefix)
        while True:
            payload = self.recv()
            if payload[0] == 94:
                assert payload[1:5] == self.REMOTE
                data, _ = string_at(payload, 5)
                received.extend(data)
            elif payload[0] == 96:
                return bytes(received)
            elif payload[0] == 20:
                self.exchange(payload)
            elif payload[0] == 80:
                self.send(b"\x52")
            else:
                assert payload[0] == 93, f"unexpected SSH message {payload[0]}"

    def finish(self):
        self.send(b"\x62" + u32(0) + ssh_string(b"exit-status") + b"\0" + u32(0))
        self.send(b"\x60" + u32(0))
        self.send(b"\x61" + u32(0))
        while True:
            packet = self.recv()
            if packet[0] == 97:
                return
            if packet[0] == 20:
                self.exchange(packet)
            else:
                assert packet[0] in (80, 82, 93, 96), f"unexpected SSH message {packet[0]}"

    def expect_eof(self):
        try:
            while self.sock.recv(4096):
                pass
        except ConnectionResetError:
            pass


class Output:
    def __init__(self):
        self.input_written = threading.Event()
        self.marker_read = threading.Event()
        self.stdout = bytearray()


def stop(process):
    if process.poll() is None:
        process.terminate()
        try:
            process.wait(timeout=3)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()


@contextlib.contextmanager
def listener():
    with socket.socket() as sock:
        sock.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 65536)
        sock.bind(("127.0.0.1", 0))
        sock.listen()
        sock.settimeout(10)
        yield sock


@contextlib.contextmanager
def openssh(directory, identity, limit):
    executable = shutil.which("sshd") or "/usr/sbin/sshd"
    host = directory / "host_ed25519"
    subprocess.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", str(host)], check=True)
    with listener() as sock:
        port = sock.getsockname()[1]
    config = directory / "sshd_config"
    config.write_text(f"""ListenAddress 127.0.0.1
Port {port}
HostKey {host}
AuthorizedKeysFile {identity}.pub
PidFile {directory / 'sshd.pid'}
StrictModes no
UsePAM no
PasswordAuthentication no
KbdInteractiveAuthentication no
PermitUserRC no
DisableForwarding yes
RekeyLimit {limit}
LogLevel DEBUG2
""")
    command = [executable, "-De", "-f", str(config)]
    if os.getuid() != 0 or not Path("/run/sshd").is_dir():
        # Run with a private /run and devpts. The PTYs in this namespace use
        # our own gid, so sshd must use that gid for its tty group.
        group = directory / "group"
        lines = Path("/etc/group").read_text().splitlines()
        group.write_text("\n".join(line for line in lines if not line.startswith("tty:"))
                         + f"\ntty:x:{os.getgid()}:\n")
        command = ["bwrap", "--die-with-parent", "--ro-bind", "/", "/", "--dev", "/dev", "--tmpfs", "/run",
                   "--dir", "/run/sshd", "--ro-bind", str(group), "/etc/group",
                   "--tmpfs", pwd.getpwuid(os.getuid()).pw_dir, *command]
    log_path = directory / "sshd.log"
    with log_path.open("w") as log:
        server = subprocess.Popen(command, stdin=subprocess.DEVNULL, stderr=log)
        try:
            deadline = time.monotonic() + 5
            while "Server listening" not in log_path.read_text():
                assert server.poll() is None and time.monotonic() < deadline, log_path.read_text()
                time.sleep(0.025)
            yield port, log_path
        finally:
            stop(server)


@contextlib.contextmanager
def client_command(args, binary, name, port, identity, command, env, stderr):
    base = ["-y", "-p", str(port), f"{name}@{args.target_host}", *command]
    if not args.guest_port:
        Path(env["HOME"]).mkdir()
        yield [str(Path(binary).resolve()), "-i", str(identity), *base]
        return

    management = [
        "ssh", "-F", "/dev/null", "-T", "-p", str(args.guest_port),
        "-i", str(args.guest_key), "-o", "IdentitiesOnly=yes", "-o", "IdentityAgent=none",
        "-o", "BatchMode=yes", "-o", "StrictHostKeyChecking=yes",
        "-o", f"UserKnownHostsFile={args.guest_known_hosts}", "-o", "GlobalKnownHostsFile=/dev/null",
        f"{args.guest_user}@127.0.0.1",
    ]
    home = f"/tmp/akuma-ssh-suite-{uuid.uuid4().hex}"
    remote_key = f"{home}/identity"
    remote_env = [f"HOME={home}"] + [f"{key}={value}" for key, value in env.items() if key.startswith("SSH_")]
    try:
        subprocess.run(
            [*management, f"umask 077; mkdir {home} && cat > {remote_key}"],
            input=identity.read_bytes(), check=True, timeout=10,
        )
        runner = shlex.join(["env", *remote_env, binary, "-i", remote_key, *base])
        yield [*management, f"exec {runner} 2>{home}/client.stderr"]
        subprocess.run(
            [*management, f"cat {home}/client.stderr"], stdin=subprocess.DEVNULL,
            stdout=stderr, timeout=10, check=True,
        )
    finally:
        subprocess.run([*management, f"rm -rf {home}"], stdin=subprocess.DEVNULL, timeout=10, check=True)


def run_client(args, binary, name, directory, port, identity, command, data=b"", *,
               output=None, settings=None, timeout=9, read_delay=0, marker=b"",
               bad_stdout=False, closed_stdout=False):
    output = output or Output()
    env = {name: val for name, val in os.environ.items() if not name.startswith("SSH_")}
    env.update(HOME=str(directory / "home"), SSH_AUTO_RECONNECT="0", SSH_ALIVE_INTERVAL="0")
    env.update(settings or {})
    with tempfile.TemporaryFile() as stderr, contextlib.ExitStack() as stack:
        argv = stack.enter_context(client_command(args, binary, name, port, identity, command, env, stderr))
        sink = stack.enter_context(open("/dev/full", "wb")) if bad_stdout else subprocess.PIPE
        with subprocess.Popen(argv, stdin=subprocess.PIPE, stdout=sink, stderr=stderr, env=env) as client:
            def write_input():
                try:
                    with client.stdin:
                        client.stdin.write(data)
                        client.stdin.flush()
                        output.input_written.set()
                except BrokenPipeError:
                    pass

            def read_output():
                if read_delay:
                    time.sleep(read_delay)
                with client.stdout:
                    while chunk := client.stdout.read1(65536):
                        output.stdout.extend(chunk)
                        if marker and marker in output.stdout:
                            output.marker_read.set()

            workers = [threading.Thread(target=write_input)]
            if closed_stdout:
                client.stdout.close()
            elif not bad_stdout:
                workers.append(threading.Thread(target=read_output))
            for thread in workers:
                thread.start()
            start = time.monotonic()
            try:
                code = client.wait(timeout=timeout)
            except subprocess.TimeoutExpired:
                stop(client)
                code = None
            finally:
                for thread in workers:
                    thread.join()
            elapsed = time.monotonic() - start
        stack.close()
        stderr.seek(0)
        return code, bytes(output.stdout), stderr.read().decode(errors="replace"), elapsed


def sample(size):
    return bytes(range(251)) * (size // 251) + bytes(range(size % 251))


def check(result, expected, old):
    code, stdout, stderr, elapsed = result
    if old:
        # The old client prints its connection / TOFU diagnostics and an
        # extra newline on stdout. Check its actual remote bytes in A/B runs.
        stdout = re.sub(rb"^\[ssh\] connecting[^\n]*\nWarning: permanently added [^\n]*\n", b"", stdout)
        if stdout.endswith(b"\n"):
            stdout = stdout[:-1]
    assert code == 0 and stdout == expected, (
        f"{'timeout' if code is None else f'exit {code}'}, {len(stdout)}/{len(expected)} output bytes "
        f"after {elapsed:.1f}s, stderr={stderr.strip()!r}"
    )


def real_case(args, binary, case, directory, identity, old):
    name = pwd.getpwuid(os.getuid()).pw_name
    if case == "openssh-bytes":
        data = sample(3 * 1024 * 1024)
        with openssh(directory, identity, "64K") as (port, log):
            result = run_client(args, binary, name, directory, port, identity, ["cat"], data, timeout=15)
            exchanges = log.read_text().count("SSH2_MSG_NEWKEYS received")
            check(result, data, old)
            assert exchanges >= 30, f"only {exchanges} completed exchanges"
            return f"{exchanges} exchanges, {len(data)} bytes each way"
    if case == "openssh-pty":
        command = b"printf 'before-%s\\n' marker; sleep 3; printf 'after-%s\\n' marker; exit 17\n"
        with openssh(directory, identity, "16K 1s") as (port, log):
            code, stdout, stderr, elapsed = run_client(
                args, binary, name, directory, port, identity, [], command,
            )
            trace = log.read_text()
            assert code == 17 and b"before-marker" in stdout and b"after-marker" in stdout, (
                f"exit {code} in {elapsed:.1f}s, before={b'before-marker' in stdout}, "
                f"after={b'after-marker' in stdout}, KEXINIT sent={trace.count('SSH2_MSG_KEXINIT sent')}, "
                f"NEWKEYS received={trace.count('SSH2_MSG_NEWKEYS received')}, {stderr.strip()}"
            )
            assert trace.count("SSH2_MSG_NEWKEYS received") >= 2
            return "PTY stayed live across timed rekey and returned status 17"
    with openssh(directory, identity, "16K 1s") as (port, log):
        settings = {"SSH_ALIVE_INTERVAL": "1", "SSH_ALIVE_COUNT_MAX": "2"} if case == "openssh-keepalive" else {}
        result = run_client(
            args, binary, name, directory, port, identity,
            ["printf before; sleep 4; printf after"], settings=settings,
        )
        trace = log.read_text()
        try:
            check(result, b"beforeafter", old)
        except AssertionError as failure:
            raise AssertionError(
                f"{failure}; KEXINIT sent={trace.count('SSH2_MSG_KEXINIT sent')}, "
                f"NEWKEYS received={trace.count('SSH2_MSG_NEWKEYS received')}, before={b'before' in result[1]}"
            ) from failure
        assert trace.count("SSH2_MSG_NEWKEYS received") >= 2
        return "timed OpenSSH rekey completed"


def fake_case(args, binary, case, directory, identity, old):
    data = {
        "zero-window": sample(512 * 1024),
        "tcp-backpressure": sample(5 * 1024 * 1024),
        "client-bytes": sample(160 * 1024),
        "setup-window": sample(4096),
    }.get(case, b"")
    output = Output()
    errors = []
    status = []
    settings = {}
    if case == "client-bytes":
        settings["SSH_REKEY_BYTES"] = "32768"
    if case == "client-time":
        settings["SSH_REKEY_SECONDS"] = "1"
    if case == "partial-keepalive":
        settings.update(SSH_ALIVE_INTERVAL="1", SSH_ALIVE_COUNT_MAX="1")
    if case == "command-lost":
        settings["SSH_AUTO_RECONNECT"] = "1"
    if case == "rekey-stall":
        settings.update(SSH_ALIVE_INTERVAL="1", SSH_ALIVE_COUNT_MAX="1")
    expected = b"ok"
    if case == "stdout-backpressure":
        expected = sample(512 * 1024) + expected

    def scenario(peer):
        if case == "before-exec-reply":
            peer.setup(before_exec=peer.exchange)
        elif case == "setup-window":
            peer.setup(
                window=0,
                before_exec=lambda: peer.send(b"\x5d" + u32(0) + u32(len(data))),
            )
        elif case == "zero-window":
            peer.setup(window=0)
            time.sleep(0.5)
            if not args.guest_port:
                assert not output.input_written.is_set(), "stdin drained despite a zero channel window"
            # Assert that only transport messages arrive until after rekey.
            peer.exchange()
            peer.send(b"\x5d" + u32(0) + u32(len(data)))
        else:
            peer.setup(window=max(2**20, len(data)))

        if case == "command-lost":
            return  # the command was accepted, and now the connection breaks
        if case in ("fragment-and-repeat", "non-strict"):
            peer.exchange(fragment=True, guess=True, in_flight=lambda msg: None)
            peer.exchange(fragment=True)
        if case == "rekey-stall":
            peer.exchange(stall=True, in_flight=lambda msg: None)
            return
        if case == "changed-host":
            peer.exchange(change_host=True, in_flight=lambda msg: None)
            return
        if case == "partial-keepalive":
            wire = peer.encode(b"\x02" + ssh_string(b"x" * 1024))
            try:
                for byte in wire[:40]:
                    peer.sock.sendall(bytes([byte]))
                    time.sleep(0.12)
            except (BrokenPipeError, ConnectionResetError):
                pass
            return
        if case == "client-time":
            while True:
                message = peer.recv()
                if message[0] == 20:
                    # These application packets were sent before the peer's
                    # KEXINIT. Its global-request reply must await NEWKEYS.
                    peer.send_data(b"early")
                    peer.send(b"\x50" + ssh_string(b"keepalive@fixture") + b"\x01")
                    peer.exchange(message)
                    peer.recv(82)
                    break
                assert message[0] == 96
        prefix = bytearray()
        if case == "tcp-backpressure":
            time.sleep(0.6)
            peer.send_data(b"live")
            assert output.marker_read.wait(1.5), "client could not read while TCP send was backpressured"

            def in_flight(message):
                assert message[0] == 94, f"unexpected in-flight message {message[0]}"
                chunk, _ = string_at(message, 5)
                prefix.extend(chunk)

            peer.exchange(in_flight=in_flight)
        if case == "stdout-backpressure":
            for offset in range(0, len(expected) - 2, 16384):
                peer.send_data(expected[offset:offset + 16384])
            peer.sock.settimeout(1.2)
            peer.exchange(in_flight=lambda msg: None)
            peer.sock.settimeout(6)
            assert not output.stdout, "stdout reader started before exchange completed"
        if case in ("stdout-error", "stdout-closed"):
            peer.send_data(b"ok")
            peer.expect_eof()
            return
        # Some scenarios consume an early EOF while waiting for KEXINIT.
        if data:
            assert peer.collect_input(prefix) == data, "upload content mismatch"
        peer.send_data(b"ok")
        peer.finish()
        status.append(peer.rekeys)

    with listener() as sock:
        def serve():
            try:
                conn, _ = sock.accept()
                with conn:
                    conn.settimeout(7)
                    public = base64.b64decode(Path(str(identity) + ".pub").read_text().split()[1])
                    scenario(FakePeer(conn, public, advertise_strict=case != "non-strict"))
            except Exception as error:
                errors.append(f"{type(error).__name__}: {error}")

        server = threading.Thread(target=serve, daemon=True)
        server.start()
        result = run_client(
            args, binary, "test", directory, sock.getsockname()[1], identity, ["ignored"],
            data, output=output, settings=settings, timeout=36 if case == "rekey-stall" else 9,
            read_delay=2.5 if case == "stdout-backpressure" else 0,
            marker=b"live" if case == "tcp-backpressure" else "",
            bad_stdout=case == "stdout-error", closed_stdout=case == "stdout-closed",
        )
        server.join(6)
        sock.settimeout(0.1)
        with contextlib.suppress(TimeoutError):
            sock.accept()[0].close()
            errors.append("the client connected again")

    assert not server.is_alive(), "fake server did not finish"
    assert not errors, f"{'; '.join(errors)}; client exit {result[0]}, stderr={result[2].strip()!r}"
    code, _, stderr, elapsed = result
    if case == "command-lost":
        assert code == 255 and "not sent again" in stderr, result
        return "a command whose connection broke is not run again"
    if case == "rekey-stall":
        minimum = 5 if args.guest_port else 29
        assert code == 255 and "SSH rekey timed out" in stderr and minimum <= elapsed < 36, result
        return f"absolute rekey deadline after {elapsed:.1f}s with valid traffic"
    if case == "changed-host":
        assert code == 255 and "HAS CHANGED during SSH rekey" in stderr, result
        return "second valid signature from a different host key refused"
    if case == "partial-keepalive":
        minimum = 0.75 if args.guest_port else 1.8
        assert code == 255 and "not responding" in stderr and minimum <= elapsed < 4.5, result
        return f"incomplete packets did not postpone {elapsed:.1f}s liveness timeout"
    if case in ("stdout-error", "stdout-closed"):
        assert code == 255 and "stdout write failed" in stderr, result
        return "failed sink reported"
    prefix = {"tcp-backpressure": b"live", "client-time": b"early"}.get(case, b"")
    check(result, prefix + expected, old)
    if case == "setup-window":
        return "window adjustment before exec reply applied to the local channel"
    required = 3 if case == "client-bytes" else 2 if case in ("fragment-and-repeat", "non-strict") else 1
    assert status and status[0] >= required, f"only {status} rekeys"
    return f"{status[0]} completed rekeys, content matched"


CASES = (
    "openssh-time", "openssh-keepalive", "openssh-pty", "openssh-bytes", "before-exec-reply", "setup-window", "fragment-and-repeat",
    "non-strict", "zero-window", "tcp-backpressure", "stdout-backpressure", "stdout-error", "stdout-closed", "client-bytes",
    "client-time", "rekey-stall", "changed-host", "partial-keepalive", "command-lost",
)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("client", help="path of the new client")
    parser.add_argument("--old-client", help="also run the unchanged baseline against the same cases")
    parser.add_argument("--case", choices=CASES, action="append")
    parser.add_argument("--target-host", help="address of the host loopback from the guest (default 10.0.2.2)")
    parser.add_argument("--guest-port", type=int, help="local TCP port forwarded to the Akuma guest sshd")
    parser.add_argument("--guest-key", type=Path, help="explicit throwaway management identity authorized by the guest")
    parser.add_argument("--guest-known-hosts", type=Path, help="known-hosts file for the local guest forward")
    parser.add_argument("--guest-user", default="root")
    args = parser.parse_args()
    if args.guest_port and not (args.guest_key and args.guest_known_hosts):
        parser.error("--guest-port needs --guest-key and --guest-known-hosts")
    if not args.guest_port and args.target_host not in (None, "127.0.0.1"):
        parser.error("local clients use only 127.0.0.1")
    args.target_host = args.target_host or ("10.0.2.2" if args.guest_port else "127.0.0.1")

    passed = True
    for binary, old in [(args.old_client, True), (args.client, False)]:
        if binary is None:
            continue
        for case in args.case or CASES:
            if args.guest_port and case in ("stdout-backpressure", "stdout-error", "stdout-closed"):
                print(f"SKIP {case} (local stdout fixture, guest stdio passes through management SSH)", flush=True)
                continue
            with tempfile.TemporaryDirectory(prefix="akuma-ssh-suite-") as tmp:
                directory = Path(tmp)
                identity = directory / "identity"
                subprocess.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", str(identity)], check=True)
                run_case = real_case if case.startswith("openssh-") else fake_case
                label = f"{'old' if old else 'new'} {case}"
                try:
                    detail = run_case(args, binary, case, directory, identity, old)
                except AssertionError as error:
                    print(f"FAIL {label}  {error}", flush=True)
                    passed = passed and old
                else:
                    print(f"PASS {label}  {detail}", flush=True)
    return 0 if passed else 1


if __name__ == "__main__":
    raise SystemExit(main())
