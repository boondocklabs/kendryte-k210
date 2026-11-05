#!/usr/bin/env python3
"""Inspect a MaixPy REPL without changing flash.

Uses POSIX termios; no third-party packages. Interrupts a running Python script
and restores the friendly REPL on exit. Does not explicitly toggle DTR/RTS;
some USB serial adapters reset the board when opened.
"""
import argparse
import os
import select
import termios
import time


def read_until_quiet(fd, timeout=3.0, quiet=0.25):
    deadline = time.monotonic() + timeout
    result = bytearray()
    while time.monotonic() < deadline:
        wait = min(quiet, max(0, deadline - time.monotonic()))
        ready, _, _ = select.select([fd], [], [], wait)
        if ready:
            chunk = os.read(fd, 4096)
            if not chunk:
                break
            result.extend(chunk)
        elif result:
            break
    return bytes(result)


def probe(port, code):
    fd = os.open(port, os.O_RDWR | os.O_NOCTTY | os.O_NONBLOCK)
    original = termios.tcgetattr(fd)
    try:
        attrs = termios.tcgetattr(fd)
        attrs[0] = attrs[1] = attrs[3] = 0
        attrs[2] = termios.CS8 | termios.CREAD | termios.CLOCAL
        attrs[4] = attrs[5] = termios.B115200
        attrs[6][termios.VMIN] = 0
        attrs[6][termios.VTIME] = 0
        termios.tcsetattr(fd, termios.TCSANOW, attrs)
        initial = read_until_quiet(fd, timeout=1)
        print(initial.decode('utf-8', errors='replace'), end='')
        for _ in range(6):
            os.write(fd, b'\x03\x03\r\x01')
            response = read_until_quiet(fd)
            print(response.decode('utf-8', errors='replace'), end='')
            if b'raw REPL' in response:
                break
        else:
            raise RuntimeError('No MaixPy raw REPL response; no probe executed')
        payload = memoryview(code.encode('utf-8') + b'\x04')
        while payload:
            _, writable, _ = select.select([], [fd], [], 2)
            if not writable:
                raise RuntimeError('Serial write timed out')
            count = os.write(fd, payload[:64])
            payload = payload[count:]
            time.sleep(0.01)
        # Raw REPL ends stdout and stderr with separate EOT markers.
        result = bytearray()
        deadline = time.monotonic() + 8
        while time.monotonic() < deadline:
            result.extend(read_until_quiet(fd, timeout=0.5, quiet=0.1))
            if result.count(b'\x04') >= 2:
                break
        print(result.decode('utf-8', errors='replace').replace('\x04', '\n[EOT]\n'))
        if result.count(b'\x04') < 2:
            raise RuntimeError('Probe did not complete within eight seconds')
    finally:
        os.write(fd, b'\x02')
        read_until_quiet(fd, timeout=0.5)
        termios.tcsetattr(fd, termios.TCSANOW, original)
        os.close(fd)


PROBE = '''import sys, os, machine
print("IDENTITY", os.uname())
print("IMPLEMENTATION", sys.implementation)
print("MACHINE_API", dir(machine))
from Maix import freq
print("FREQUENCIES", freq.get())
try:
 from board import board_info
 print("BOARD", [(n, getattr(board_info, n)) for n in dir(board_info) if not n.startswith('_')])
except Exception as e:
 print("BOARD_INFO", repr(e))
'''

if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('port')
    parser.add_argument('--code-file', help='Run a custom probe instead of identity discovery')
    args = parser.parse_args()
    if args.code_file:
        with open(args.code_file) as source:
            code = source.read()
    else:
        code = PROBE
    probe(args.port, code)
