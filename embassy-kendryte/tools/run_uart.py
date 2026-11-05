#!/usr/bin/env python3
"""SRAM-only Maix Dock async UART validation. Requires kflash==1.1.6.

Uses the uploader's existing connection; never reopens the CH340 or writes flash.
Binary transfer contents are verified, while the log records lengths and hashes.
"""
import argparse
import hashlib
import difflib
from pathlib import Path
import struct
import time
from kflash import KFlash
from serial_transport import BufferedSerial, DirectSerial, ShortRead
from uart_protocol import echo_payload, echo_request, fnv1a


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('port')
    parser.add_argument('firmware', type=Path)
    parser.add_argument('--echo-rounds', type=int, default=1, help='Repeat 4096-byte echo checks for stress testing')
    parser.add_argument('--vary-pattern', action='store_true', help='Vary long-frame byte patterns, including random and constant data')
    parser.add_argument('--direct-reader', action='store_true', help='Diagnostic: use the old synchronous host read path')
    parser.add_argument('--legacy-firmware', action='store_true', help='Skip trace command for pre-diagnostic ELF comparisons')
    parser.add_argument('--receive-pause-ms', type=int, default=0, help='Diagnostic host-reader stall after echo header')
    parser.add_argument('--log', type=Path, default=Path('k210-hal/hardware/async-uart-sram-test.log'))
    args = parser.parse_args()
    if args.echo_rounds < 1:
        parser.error('--echo-rounds must be at least 1')
    args.log.parent.mkdir(parents=True, exist_ok=True)
    args.log.write_text('')
    lines = []
    passed = False

    def report(line):
        print(line, flush=True)
        lines.append(line)
        with args.log.open('a') as log:
            log.write(line + '\n')

    def check(transport):
        exact = transport.read_exact

        def expect(data):
            actual = exact(len(data))
            if actual != data:
                raise RuntimeError(f'expected {data!r}, got {actual!r}')

        def command(code, payload=b''):
            transport.write_all(b'KUA1' + bytes([code]) + payload)

        boot = bytearray()
        deadline = time.monotonic() + 10
        while b'READY ASYNC UART\n' not in boot and time.monotonic() < deadline:
            boot.extend(exact(1))
        report(boot.decode('utf-8', errors='replace').strip())
        if b'READY ASYNC UART\n' not in boot:
            raise RuntimeError('no async UART ready marker')
        for round_index, n in enumerate([0, 1, 7, 8, 9, 255, 1024] + [4096] * args.echo_rounds):
            data = echo_payload(n, round_index, args.vary_pattern)
            command(1, echo_request(data, n))
            if n == 4096 and args.receive_pause_ms:
                time.sleep(args.receive_pause_ms / 1000)
            header = exact(4)
            if header == b'RXER':
                raise RuntimeError(f'device RX timeout received/IRQ-received/dropped={struct.unpack("<3I", exact(12))}')
            if header != b'DATA':
                raise RuntimeError(f'unexpected echo header: {header!r}')
            expect(struct.pack('<H', n))
            try:
                actual = exact(n)
            except ShortRead as error:
                # Identify likely byte deletions in the deterministic pattern,
                # then query the still-running device rather than retrying away
                # evidence of a short transfer.
                edits = [edit for edit in difflib.SequenceMatcher(None, data, error.data, autojunk=False).get_opcodes() if edit[0] != 'equal']
                report(f'DIAGNOSTIC TX edits (expected/actual ranges): {edits[:32]}')
                command(5)
                expect(b'STATS')
                report(f'DIAGNOSTIC irq/rx/dropped/tx_wakes/led/idle={struct.unpack("<6I", exact(24))}')
                if not args.legacy_firmware:
                    command(8)
                    expect(b'TRACE')
                    trace = struct.unpack('<5I', exact(20))
                    expected_hash = fnv1a(data)
                    report(f'DIAGNOSTIC device echo sequence/received length/FNV1a/TX enqueued/manual-RX-TX flags={trace}; expected FNV1a={expected_hash}')
                raise
            if actual != data:
                raise RuntimeError(f'echo mismatch for {n} bytes')
            if not args.legacy_firmware:
                command(8)
                expect(b'TRACE')
                trace = struct.unpack('<5I', exact(20))
                if trace[1:] != (n, fnv1a(data), n + 6, 0):
                    raise RuntimeError(f'device accounting mismatch or manual IRQ service: sequence/length/checksum/enqueued/flags={trace}')
            report(f'PASS async RX/TX echo bytes={n} sha256={hashlib.sha256(actual).hexdigest()}')
        command(2)
        expect(b'PAUSE\n')
        data = bytes(i & 255 for i in range(768))
        transport.write_all(data)
        expect(b'BUFFERED')
        if exact(len(data)) != data:
            raise RuntimeError('buffered RX mismatch')
        report('PASS RX interrupts buffered 768 bytes while consumer slept 200 ms')
        command(4)
        expect(b'CANCEL OK\n')
        command(1, struct.pack('<H', 5) + b'RETRY')
        expect(b'DATA' + struct.pack('<H', 5) + b'RETRY')
        report('PASS cancelled pending read, subsequent interrupt-driven read succeeds')
        command(6)
        prefix = bytearray()
        while not prefix.endswith(b'CANCELTX'):
            prefix.extend(exact(1))
            if len(prefix) > 128:
                raise RuntimeError('missing TX cancellation marker')
        accepted, = struct.unpack('<H', exact(2))
        if prefix[:-8] != bytes([0xa5]) * accepted or accepted == 0:
            raise RuntimeError('cancelled pending write changed the byte stream')
        report(f'PASS pending TX cancellation preserves exactly {accepted} completed bytes; flush and subsequent writes succeed')
        command(7)
        data = bytes((i * 13 + 3) & 255 for i in range(4096))
        transport.write_all(data)
        expected = bytes((i * 29 + 7) & 255 for i in range(4096))
        if exact(4096) != expected:
            raise RuntimeError('full-duplex TX mismatch')
        expect(b'FULLDUPLEX OK\n')
        report('PASS full-duplex 4096 bytes each direction; LED timer task advanced during transfer')
        command(5)
        expect(b'STATS')
        before = struct.unpack('<6I', exact(24))
        if before[2] != 0 or before[3] == 0:
            raise RuntimeError(f'unexpected drops or no TX interrupt wakeups: {before}')
        report('PASS no RX drops during normal transfers; TX FIFO wake interrupts observed')
        command(3)
        expect(b'FLOOD\n')
        transport.write_all(bytes(i & 255 for i in range(1536)))
        expect(b'OVERFLOW OK\n')
        report('PASS 1536-byte flood reports overflow, retains oldest 1024 bytes, and recovers')
        command(1, struct.pack('<H', 4) + b'LIVE')
        expect(b'DATA' + struct.pack('<H', 4) + b'LIVE')
        command(5)
        expect(b'STATS')
        stats = struct.unpack('<6I', exact(24))
        irq, received, dropped, tx_wakes, blinks, idle = stats
        if not (irq > 0 and received > 0 and dropped == 512 and tx_wakes > 0 and blinks > 0 and idle > 0):
            raise RuntimeError(f'invalid counters: {stats}')
        report(f'PASS counters irq={irq} received={received} dropped={dropped} tx_wakes={tx_wakes} led={blinks} idle={idle}')
        # Once drained and awaiting RX, TXWM must be masked. No timer poll is
        # used by the server. Observe a quiet interval for interrupt storms.
        time.sleep(0.3)
        command(5)
        expect(b'STATS')
        after = struct.unpack('<6I', exact(24))
        if (after[0] - irq) & 0xffffffff > 100:
            raise RuntimeError('UART interrupt storm while idle')
        if after[4] <= blinks:
            raise RuntimeError('LED task stopped while UART reader awaited input')
        report('PASS idle UART has no interrupt storm; LED task continues while read awaits RX')

    def callback(*items, **kwargs):
        nonlocal passed
        print(*items, **kwargs, flush=True)
        if 'Boot user code from SRAM' not in ' '.join(str(item) for item in items):
            return
        try:
            port = uploader.loader._port
            port.timeout = 0.1
            capture = DirectSerial(port) if args.direct_reader else BufferedSerial(port)
            try:
                check(capture)
            finally:
                capture.close()
                report(f'CAPTURE received={capture.received} high_water={capture.high_water}')
            passed = True
            report('PASS async UART hardware validation; SPI flash was not written')
        except Exception as error:
            report(f'FAIL: {error}')
        finally:
            args.log.parent.mkdir(parents=True, exist_ok=True)
            args.log.write_text('\n'.join(lines) + '\n')

    KFlash.print_callback = callback
    uploader = KFlash()
    try:
        uploader.process(terminal=False, dev=args.port, baudrate=115200,
                         board='dan', sram=True, file=str(args.firmware), noansi=True)
    except Exception as error:
        if str(error) != 'Burn SRAM OK':
            raise
    if not passed:
        raise SystemExit('async UART validation failed; inspect ' + str(args.log))


if __name__ == '__main__':
    main()
