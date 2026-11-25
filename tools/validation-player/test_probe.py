"""Exercise the packaged Rust client's controller and game sockets, without Java or npm."""
from contextlib import contextmanager
import hashlib
import io
import json
from pathlib import Path
import select
import socket
import struct
import subprocess
import unittest
import uuid

HERE = Path(__file__).resolve().parent
# Golden packet IDs, independent of the Rust tables. Columns: released aliases,
# position, disguised chat, keepalive in, health, loaded, command, chat, keepalive out, respawn.
CASES = (
    ('1.20.1',               60, 27, 35, 87, None, 4, 5, 18, 7),
    ('1.20.2',               62, 28, 36, 89, None, 4, 5, 20, 8),
    ('1.20.3 1.20.4',        62, 28, 36, 91, None, 4, 5, 21, 8),
    ('1.20.5 1.20.6',        64, 30, 38, 93, None, 4, 6, 24, 9),
    ('1.21 1.21.1',          64, 30, 38, 93, None, 4, 6, 24, 9),
    ('1.21.2 1.21.3',        66, 30, 39, 98, None, 5, 7, 26, 10),
    ('1.21.4',               66, 30, 39, 98, 42,   5, 7, 26, 10),
    ('1.21.5',               65, 29, 38, 97, 42,   5, 7, 26, 10),
    ('1.21.6',               65, 29, 38, 97, 43,   6, 8, 27, 11),
    ('1.21.7 1.21.8',        65, 29, 38, 97, 43,   6, 8, 27, 11),
    ('1.21.9 1.21.10',       70, 33, 43, 102, 43,  6, 8, 27, 11),
    ('1.21.11',              70, 33, 43, 102, 43,  6, 8, 27, 11),
    ('26.1 26.1.1 26.1.2',   72, 33, 44, 104, 44,  7, 9, 28, 12),
    ('26.2',                 72, 33, 44, 104, 44,  7, 9, 28, 12),
    ('26.3',                 73, 33, 45, 106, 44,  7, 9, 28, 12),
)


def vi(n):
    out = bytearray()
    while n >= 128:
        out.append((n & 127) | 128)
        n >>= 7
    return bytes(out) + bytes([n])


def vint(reader):
    n = 0
    for shift in range(0, 35, 7):
        b = reader.read(1)
        if not b:
            raise EOFError('unexpected game socket EOF')
        n |= (b[0] & 127) << shift
        if b[0] < 128:
            return n
    raise ValueError('invalid VarInt')


def string(s):
    raw = s.encode()
    return vi(len(raw)) + raw


def packet(reader):
    raw = io.BytesIO(reader.read(vint(reader)))
    return vint(raw), raw.read()


def send(sock, kind, data=b''):
    raw = vi(kind) + data
    sock.sendall(vi(len(raw)) + raw)


@contextmanager
def fixture(version):
    with socket.socket() as listener:
        listener.bind(('127.0.0.1', 0))
        listener.listen(1)
        listener.settimeout(4)
        port = listener.getsockname()[1]
        with subprocess.Popen([HERE/'probe', str(port), version, 'Probe_1', 'unique_test'],
                              stdin=subprocess.PIPE, stdout=subprocess.PIPE) as proc:
            try:
                conn, _ = listener.accept()
                with conn, conn.makefile('rb') as reader:
                    conn.settimeout(4)
                    yield proc, conn, reader, port
            finally:
                if proc.poll() is None:
                    proc.kill()


class ProbeTest(unittest.TestCase):
    def test_wire(self):
        for wire, case in enumerate(CASES, 763):
            aliases, *ids = case
            for version in aliases.split():
                with self.subTest(version=version), fixture(version) as args:
                    self.exercise(wire, ids, *args)

    def exercise(self, wire, ids, proc, conn, reader, port):
        pos, disguised, keep_in, health, loaded, command, chat, keep_out, respawn = ids
        kind, raw = packet(reader)
        self.assertEqual(kind, 0)
        self.assertIn(raw, [vi(wire) + string(host) + struct.pack('>HB', port, 2)
                            for host in ('localhost', '127.0.0.1')])
        identity = uuid.UUID(bytes=hashlib.md5(b'OfflinePlayer:Probe_1').digest(), version=3).bytes
        self.assertEqual(packet(reader), (0, string('Probe_1') + (b'\x01' if wire == 763 else b'') + identity))
        proc.stdin.write(b'chat\nchat\n')  # queue one action before the readiness barrier
        proc.stdin.flush()
        send(conn, 2, identity + string('Probe_1') + b'\0' + (b'\0' if 766 <= wire <= 767 else b''))
        if wire == 763:
            self.assertFalse(select.select([conn], [], [], 0.05)[0])
            send(conn, 0x28)  # Join Game; no Play writes until the server changes state
            self.assertEqual(packet(reader), (8, string('en_us') + bytes([2, 0, 1, 127, 1, 0, 0])))
        else:
            self.assertEqual(packet(reader), (3, b''))
            finish = 2 if wire < 766 else 3
            if wire >= 766:
                send(conn, 15 if wire == 777 else 14, b'\0')
            send(conn, finish)
            nxt = packet(reader)
            if nxt[0] == 0:  # Optional client information
                nxt = packet(reader)
            if wire >= 766:
                self.assertEqual(nxt, (7, b'\0'))
                nxt = packet(reader)
            self.assertEqual(nxt, (finish, b''))
        location = struct.pack('>6d2fI', 1, 2, 3, 0, 0, 0, 90, 10, 0)
        send(conn, pos, vi(123) + location if wire >= 768 else bytes(33) + vi(123))
        ack = vi(123) + (struct.pack('>3d2f', 1, 2, 3, 90, 10) if wire == 777 else b'')
        self.assertEqual(packet(reader), (0, ack))
        if loaded is not None:
            self.assertEqual(packet(reader), (loaded, b''))
        kind, raw = packet(reader)
        self.assertEqual(kind, command)
        data = io.BytesIO(raw)
        cmd = data.read(vint(data)).decode()
        self.assertRegex(cmd, r'^tell Probe_1 ready-[a-zA-Z0-9-]+$')
        self.assertEqual(len(data.read()), 21 if wire < 766 else 0)

        def echo(text):
            if wire <= 764:
                component = lambda s: string(json.dumps(s))
            else:
                component = lambda s: b'\x08' + struct.pack('>H', len(s)) + s.encode()
            send(conn, disguised, component(text) + b'\x01' + component('Probe_1') + b'\0')

        echo('unrelated')
        send(conn, keep_in, b'12345678')
        self.assertEqual(packet(reader), (keep_out, b'12345678'))
        self.assertFalse(select.select([proc.stdout], [], [], 0)[0])
        echo(cmd.split()[-1])
        self.assertTrue(select.select([proc.stdout], [], [], 4)[0])
        self.assertEqual(proc.stdout.readline(), b'MCS_PLAYER_READY\n')
        kind, raw = packet(reader)
        self.assertEqual(kind, chat)
        self.assertTrue(raw.startswith(string('unique_test')))
        self.assertEqual(len(raw) - len(string('unique_test')), 22 if wire >= 770 else 21)
        send(conn, health, bytes(9))
        self.assertEqual(packet(reader), (respawn, b'\0'))  # no duplicate chat
        proc.stdin.write(b'quit\n')
        proc.stdin.flush()
        self.assertEqual(proc.wait(timeout=4), 0)
        self.assertEqual(reader.read(1), b'')  # actual TCP close on quit

    def test_eof_during_partial_login(self):
        with fixture('26.3') as (proc, conn, _, _port):
            conn.sendall(b'\x80')
            proc.stdin.close()
            self.assertEqual(proc.wait(timeout=3), 0)

    def test_refuse_online_mode(self):
        with fixture('1.21.1') as (proc, conn, reader, _port):
            packet(reader)
            packet(reader)
            send(conn, 1)  # encryption request: not an offline validation server
            self.assertNotEqual(proc.wait(timeout=3), 0)
            self.assertEqual(proc.stdout.read(), b'')

    def test_oversize_frame(self):
        with fixture('26.3') as (proc, conn, reader, _port):
            packet(reader)
            packet(reader)
            conn.sendall(vi(1 << 28))  # must fail before waiting for the body
            self.assertNotEqual(proc.wait(timeout=3), 0)
            self.assertEqual(proc.stdout.read(), b'')

    def test_unsupported_before_connect(self):
        for version in ('1.19.4', '26.4', '1.21-pre1'):
            proc = subprocess.run([HERE/'probe', '1', version, 'Tester', 'token'], capture_output=True)
            self.assertNotEqual(proc.returncode, 0)
            self.assertIn(b'unsupported', proc.stderr.lower())


if __name__ == '__main__':
    unittest.main()
