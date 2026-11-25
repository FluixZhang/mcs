"""Opt-in real Java server test. Supply a local official bundled server JAR."""
import argparse
import os
from pathlib import Path
import queue
import socket
import subprocess
import tempfile
import threading
import time
import zipfile


def lines(stream):
    out = queue.Queue()

    def read():
        for line in stream:
            print(line.rstrip(), flush=True)
            out.put(line.rstrip())
        out.put(None)

    threading.Thread(target=read, daemon=True).start()
    return out


def expect(out, text, timeout=30):
    deadline = time.monotonic() + timeout
    while True:
        try:
            line = out.get(timeout=max(0, deadline - time.monotonic()))
        except queue.Empty as exc:
            raise TimeoutError(f'timed out waiting for {text!r}') from exc
        if line is None:
            raise RuntimeError('process ended waiting for ' + text)
        if text in line:
            return


def command(proc, cmd):
    proc.stdin.write(cmd + '\n')
    proc.stdin.flush()


def run(args):
    if args.image:
        probe = ['docker', 'run', '--rm', '-i', '--network=host', '--entrypoint',
                 '/opt/mcs-validation-player/probe', args.image]
    else:
        binary = args.probe.resolve()
        if not binary.is_file() or not os.access(binary, os.X_OK):
            raise SystemExit(f'Rust probe not built at {binary}; build it or pass --probe PATH')
        probe = [binary]
    # Same-wire patch releases can pass against the wrong server; check the bundle label.
    with zipfile.ZipFile(args.jar) as jar:
        fields = jar.read('META-INF/versions.list').decode('utf-8').split()
    if len(fields) != 3 or fields[1] != args.version:
        raise SystemExit(f'expected a bundled {args.version} server; got {fields[1:2]}')
    with socket.socket() as sock:
        sock.bind(('127.0.0.1', 0))
        port = sock.getsockname()[1]
    with tempfile.TemporaryDirectory(prefix='mcs-probe-') as tmp:
        root = Path(tmp)
        (root/'eula.txt').write_text('eula=true\n')
        # 26.3 enables the whitelist by default. Permit only the fixture's offline UUID.
        (root/'whitelist.json').write_text(
            '[{"uuid":"2693578b-ef14-3a13-9f63-e15e2dcd0ca2","name":"McsProbe"}]\n')
        (root/'server.properties').write_text(
            f'server-ip=127.0.0.1\nserver-port={port}\nonline-mode=false\n'
            'white-list=true\nenforce-secure-profile=false\nnetwork-compression-threshold=-1\n'
            'level-type=minecraft:flat\nview-distance=2\nsimulation-distance=3\n')
        with subprocess.Popen([args.java, '-Xmx768M', '-XX:ActiveProcessorCount=2', '-jar',
                               args.jar.resolve(), 'nogui'], cwd=root, stdin=subprocess.PIPE,
                              stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True) as server:
            try:
                log = lines(server.stdout)
                expect(log, 'Done (', 90)
                command(server, 'scoreboard objectives add deaths deathCount')
                token = 'wire_' + os.urandom(8).hex()
                with subprocess.Popen([*probe, str(port), args.version, 'McsProbe', token],
                                      stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as player:
                    try:
                        expect(lines(player.stdout), 'MCS_PLAYER_READY')
                        command(player, 'chat')
                        expect(log, '<McsProbe> ' + token)
                        command(server, 'kill McsProbe')
                        expect(log, 'Killed McsProbe')
                        command(server, 'scoreboard players get McsProbe deaths')
                        expect(log, 'McsProbe has 1')
                        for _ in range(10):
                            command(server, 'data get entity McsProbe Health')
                            try:
                                expect(log, '20.0f', 1)
                                break
                            except TimeoutError:
                                pass
                        else:
                            raise AssertionError('player did not respawn')
                        command(player, 'quit')
                        if player.wait(timeout=5) != 0:
                            raise AssertionError('player failed to quit cleanly')
                        expect(log, 'McsProbe left the game')
                    finally:
                        player.stdin.close()
                        if player.poll() is None:
                            player.kill()
            finally:
                if server.poll() is None:
                    try:
                        command(server, 'stop')
                    except BrokenPipeError:
                        pass
                try:
                    server.wait(timeout=30)
                except subprocess.TimeoutExpired:
                    server.kill()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--accept-eula', action='store_true', required=True)
    parser.add_argument('--java', default='java', help='compatible Java executable')
    source = parser.add_mutually_exclusive_group()
    source.add_argument('--image', help='run the packaged probe instead of the checkout')
    source.add_argument('--probe', type=Path, help='local Rust player executable',
                        default=os.environ.get('MCS_FAKE_PLAYER_BIN', Path(__file__).resolve().parents[1] /
                                               'fake_player/target/debug/fake_player'))
    parser.add_argument('version')
    parser.add_argument('jar', type=Path)
    run(parser.parse_args())
