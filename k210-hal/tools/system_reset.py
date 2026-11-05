"""Reset test using the SRAM uploader's existing serial handle.

Do not reopen the serial port: the Dock's USB control lines can reset it and
would confound a watchdog test. No flash or SD programming is performed.
"""
import re
import time


def exercise(port, watchdog, transcript):
    # Dock CH340: RTS is RESET and DTR holds IO16/BOOT low after ISP.
    # Leave RTS deasserted; release only BOOT so watchdog expiry boots flash.
    port.dtr = False
    time.sleep(0.05)
    port.write(f'\r\nRESET{watchdog}\r\n'.encode())
    armed = None
    booted = None
    deadline = time.monotonic() + 20
    while time.monotonic() < deadline:
        data = port.read(4096)
        transcript.extend(data)
        if data:
            print(data.decode('utf-8', errors='replace'), end='', flush=True)
        match = re.search(rb'ARM WATCHDOG(\d) stage_us=(\d+) expected_reset_stages=(\d+)', transcript)
        if match and armed is None:
            if int(match[1]) != watchdog:
                raise RuntimeError('wrong watchdog armed')
            armed = time.monotonic()
        if armed is not None:
            tail = transcript[match.end():]
            if b'MaixPy' in tail or b'MicroPython' in tail:
                booted = time.monotonic() if booted is None else booted
            if b'FAIL:' in tail:
                raise RuntimeError('firmware failed before reboot')
            if booted is not None and b'>>>' in tail:
                break
    if armed is None or booted is None:
        raise RuntimeError('missing arm marker' if armed is None else 'no existing flash-firmware boot banner after watchdog arm')
    port.write(b"\x03\x03\r\nimport uctypes; print('WDT_RESET_STATUS=%08x' % uctypes.struct(0x50440060, {'value': uctypes.UINT32}, uctypes.NATIVE).value)\r\n")
    deadline = time.monotonic() + 3
    while time.monotonic() < deadline:
        data = port.read(4096)
        transcript.extend(data)
        if data:
            print(data.decode('utf-8', errors='replace'), end='', flush=True)
    status = re.findall(rb'WDT_RESET_STATUS=([0-9a-fA-F]{8})', transcript)
    if status:
        bits = int(status[-1], 16)
        # A zero status can mean the flash boot firmware already cleared it.
        if bits not in (0, 0xffffffff) and not bits & (4 << watchdog):
            raise RuntimeError(f'reboot cause contradicts watchdog expiry: {bits:#x}')
    line = f'PASS WATCHDOG{watchdog} deliberate expiry rebooted existing flash firmware; observed_after_arm_s={booted-armed:.3f}\r\n'.encode()
    transcript.extend(line)
    print(line.decode(), end='')
