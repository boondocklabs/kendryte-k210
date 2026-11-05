#!/usr/bin/env python3
"""Run the Maix Dock HAL smoke test from SRAM only; preserve SPI flash.

Requires kflash==1.1.6. Captures the UART on the uploader's existing connection,
so reopening the CH340 port cannot reset the board before reading results.
"""
import argparse
from pathlib import Path
import time
import re
from kflash import KFlash


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('port')
    parser.add_argument('firmware', type=Path)
    parser.add_argument('--log', type=Path)
    parser.add_argument('--observe-seconds', type=int, help='Override the live-update observation duration after startup/echo tests')
    parser.add_argument('--system-reset', type=int, choices=(0, 1), help='After --system checks, deliberately expire this watchdog and verify MaixPy reboot')
    modes = parser.add_mutually_exclusive_group()
    modes.add_argument('--async-flash', action='store_true', help='Validate read-only SPI3 DMA flash with Embassy')
    modes.add_argument('--flash', action='store_true', help='Validate the read-only SPI3 flash diagnostic')
    modes.add_argument('--sha-dma', action='store_true', help='Validate native SHA DMA request and complete-block burst regression')
    modes.add_argument('--e8', action='store_true', help='Validate and observe the E8 lattice LCD animation')
    modes.add_argument('--lcd', action='store_true', help='Validate the LCD demo instead of GPIO smoke test')
    modes.add_argument('--speaker-clocks-off', action='store_true', help='Validate stopped DAC clocks and static-low audio pins')
    modes.add_argument('--speaker', action='store_true', help='Validate quiet PT8211/PAM8403 speaker tones')
    modes.add_argument('--dsp', action='store_true', help='Validate the FFT/APU demo')
    modes.add_argument('--spectrum', action='store_true', help='Validate and observe the live audio spectrum')
    modes.add_argument('--camera', action='store_true', help='Validate the live GC0328 camera preview')
    modes.add_argument('--camera-layout', action='store_true', help='Validate the static DMA versus polling layout diagnostic')
    modes.add_argument('--kpu', action='store_true', help='Validate KPU tensor and convolution results')
    modes.add_argument('--kmodel', action='store_true', help='Validate labeled MNIST samples and live camera inference')
    modes.add_argument('--face', action='store_true', help='Validate YOLOv2 face model and live camera detection')
    modes.add_argument('--crypto', action='store_true', help='Validate async DMA AES/SHA vectors, cancellation and LCD throughput')
    modes.add_argument('--system', action='store_true', help='Validate watchdog feed/IRQs, RTC calendar/alarm and PWM pad waveforms')
    modes.add_argument('--interrupts', action='store_true', help='Validate PLIC, all timer channels, CLINT and FP trap context')
    modes.add_argument('--buses', action='store_true', help='Validate SPI loopback and I2C camera control')
    modes.add_argument('--wifi', action='store_true', help='Validate ESP8285 AT firmware and station scanning, without credentials')
    modes.add_argument('--mmc', action='store_true', help='Validate SD/MMC initialization and read-only sector access')
    modes.add_argument('--embassy', action='store_true', help='Validate async LED, timer, heartbeat and console tasks')
    modes.add_argument('--weather', action='store_true', help='Validate live API weather on async LCD')
    modes.add_argument('--wifi-baud', action='store_true', help='Validate 460800/921600 baud handoff and TCP echo')
    modes.add_argument('--async-wifi', action='store_true', help='Validate Embassy AT socket echo and timer progress')
    modes.add_argument('--dual-core', action='store_true', help='Validate dual-core Embassy channels, wakeups and timers')
    modes.add_argument('--embassy-face', action='store_true', help='Validate Embassy async camera/KPU/LCD face detection')
    modes.add_argument('--embassy-spectrum', action='store_true', help='Validate Embassy microphone/FFT LCD spectrum')
    modes.add_argument('--async-accelerators', action='store_true', help='Validate async KPU, APU and FFT')
    modes.add_argument('--sd-lcd', action='store_true', help='Validate live read-only SD progress/rate on LCD')
    modes.add_argument('--async-mmc', action='store_true', help='Validate read-only async SD/MMC over SPI DMA')
    modes.add_argument('--async-dw-uart', action='store_true', help='Validate buffered UART1/2/3 IRQ modes and binary loopback')
    modes.add_argument('--async-gpio-i2c', action='store_true', help='Validate GPIOHS IRQ waits and I2C FIFO IRQ transactions')
    modes.add_argument('--async-peripherals', action='store_true', help='Validate async SPI DMA and DVP frame capture')
    args = parser.parse_args()
    if args.observe_seconds is not None and args.observe_seconds <= 0:
        parser.error('--observe-seconds must be positive')
    if args.system_reset is not None and not args.system:
        parser.error('--system-reset requires --system')
    if args.e8:
        args.lcd = True
        if args.log is None:
            args.log = Path('hardware/e8-sram-test.log')
    if args.speaker_clocks_off:
        args.speaker = True
    if args.wifi_baud:
        args.async_wifi = True
    if args.log is None:
        args.log = Path('hardware/sd-lcd-sram-test.log' if args.sd_lcd else 'hardware/async-mmc-sram-test.log' if args.async_mmc else 'hardware/async-dw-uart-sram-test.log' if args.async_dw_uart else 'hardware/async-gpio-i2c-sram-test.log' if args.async_gpio_i2c else 'hardware/speaker-clocks-off-test.log' if args.speaker_clocks_off else 'hardware/speaker-sram-test.log' if args.speaker else 'hardware/embassy-weather-sram-test.log' if args.weather else 'hardware/embassy-wifi-baud-sram-test.log' if args.wifi_baud else 'hardware/async-wifi-sram-test.log' if args.async_wifi else 'hardware/dual-core-sram-test.log' if args.dual_core else 'hardware/embassy-face-sram-test.log' if args.embassy_face else 'hardware/embassy-spectrum-sram-test.log' if args.embassy_spectrum else 'hardware/async-accelerators-sram-test.log' if args.async_accelerators else 'hardware/async-peripherals-sram-test.log' if args.async_peripherals else 'hardware/embassy-sram-test.log' if args.embassy else 'hardware/mmc-sram-test.log' if args.mmc else 'hardware/wifi-sram-test.log' if args.wifi else 'hardware/buses-sram-test.log' if args.buses else 'hardware/interrupts-sram-test.log' if args.interrupts else 'hardware/face-sram-test.log' if args.face else 'hardware/kmodel-sram-test.log' if args.kmodel else 'hardware/kpu-sram-test.log' if args.kpu else 'hardware/camera-layout-test.log' if args.camera_layout else 'hardware/camera-sram-test.log' if args.camera else 'hardware/spectrum-sram-test.log' if args.spectrum else 'hardware/dsp-sram-test.log' if args.dsp else 'hardware/lcd-sram-test.log' if args.lcd else 'hardware/sram-test.log')
    transcript = bytearray()
    passed = False

    def log(*items, **kwargs):
        nonlocal passed
        print(*items, **kwargs, flush=True)
        if 'Boot user code from SRAM' not in ' '.join(str(item) for item in items):
            return
        port = uploader.loader._port
        port.timeout = 0.1
        deadline = time.monotonic() + (120 if args.weather or args.async_wifi else 60 if args.async_flash or args.crypto or args.system or args.sd_lcd or args.async_mmc or args.async_dw_uart or args.dual_core or args.embassy_face or args.embassy_spectrum or args.async_accelerators or args.async_peripherals or args.face or args.wifi else 30 if args.kmodel else 10)
        while time.monotonic() < deadline:
            data = port.read(4096)
            if data:
                transcript.extend(data)
                print(data.decode('utf-8', errors='replace'), end='', flush=True)
            if b'FAIL:' in transcript:
                tail = port.read(4096)
                transcript.extend(tail)
                print(tail.decode('utf-8', errors='replace'), end='', flush=True)
                break
            if b'READY echo:' in transcript:
                break
        required = (b'PASS GPIO allocation', b'PASS GPIO drop and reclaim', b'PASS delay', b'PASS UART flush', b'READY echo:')
        if args.sd_lcd:
            required = (b'PASS SD LCD async CRC reads/progress/rate', b'READY echo:')
        if args.async_mmc:
            required = (b'PASS ASYNC MMC init', b'PASS ASYNC MMC repeated64/consecutive/final-sector CRC DMA', b'PASS ASYNC MMC cancellation/bounds/CS/DMA/reinitialize', b'PASS ASYNC MMC CMD18/CMD12 compare64/end/cancel/recovery', b'PASS ASYNC MMC 25MHz batch64 stress8MiB CRC/exact', b'PASS ASYNC MMC data baud_divider=16 requested_hz=25000000', b'PASS ASYNC MMC stalled-transfer timeout/recovery', b'READY echo:')
        if args.async_dw_uart:
            required = tuple(f'PASS ASYNC DW UART{u} baud={b}'.encode() for u in (1,2,3) for b in (115200,460800,921600)) + tuple(f'PASS ASYNC DW UART{u} overflow=257'.encode() for u in (1,2,3)) + (b'READY echo:',)
        if args.async_gpio_i2c:
            required = (b'PASS ASYNC GPIO', b'PASS ASYNC I2C0', b'PASS ASYNC I2C1', b'PASS ASYNC I2C2', b'READY echo:')
        if args.speaker:
            required = (b'PASS SPEAKER LEFT', b'PASS SPEAKER RIGHT', b'PASS SPEAKER BOTH', b'READY echo:')
        if args.speaker_clocks_off:
            required += (b'PASS SPEAKER clocks stopped cer=0 iter=0 ier=0 IO33/34/35=GPIO_LOW',)
        if args.weather:
            required = (b'PASS WEATHER API HTTP/JSON', b'PASS WEATHER LCD async DMA', b'READY echo:')
        if args.async_wifi:
            required = (b'PASS ASYNC WIFI cancellation/reset recovery', b'PASS ASYNC WIFI initialize/scan', b'PASS ASYNC WIFI join/IPv4/DNS',
                        b'PASS ASYNC WIFI binary TCP echo cycle=2', b'PASS ASYNC WIFI sockets and concurrent timers',
                        b'PASS ASYNC WIFI UART2 buffered RX', b'READY echo:')
        if args.wifi_baud:
            required += (b'PASS BAUD echo requested=460800', b'PASS BAUD echo requested=921600',
                         b'PASS BAUD cancelled handoff and reset to 115200', b'PASS BAUD high-speed reset to 115200')
        if args.dual_core:
            required = (b'PASS DUAL channel ping-pong 20000', b'PASS DUAL cross-core wakeups and WFI',
                        b'PASS DUAL timers on both cores', b'PASS DUAL nested critical sections and shared memory', b'READY echo:')
        if args.embassy_face:
            required = (b'PASS FACE model v3', b'PASS FACE KPU multi-load', b'PASS FACE KPU RGB word upload',
                        b'PASS FACE resident model 9000 floats', b'PASS FACE pipeline buffer isolation',
                        b'PASS EMBASSY FACE cancelled capture collection', b'PASS EMBASSY FACE cancelled inference collection',
                        b'PASS EMBASSY FACE live async camera/KPU/LCD', b'READY echo:')
        if args.embassy_spectrum:
            required = (b'PASS ASYNC LCD pixel DMA cancellation/recovery and odd/packed sources', b'PASS EMBASSY spectrum: async microphone + APU + FFT + DMA LCD', b'READY echo:')
        if args.async_accelerators:
            required = tuple(f'PASS ASYNC FFT {n} impulse/inverse/tone'.encode() for n in (64, 128, 256, 512)) + (
                b'PASS ASYNC FFT cancellation/recovery', b'PASS ASYNC KPU pointwise/spatial/channels/pooling',
                b'PASS ASYNC KPU cancelled layer collection/reuse', b'PASS ASYNC APU voice/cancellation/recovery',
                b'PASS ASYNC APU sixteen direction blocks', b'READY echo:')
        if args.async_peripherals:
            required = (b'PASS ASYNC SPI0 DMA', b'PASS ASYNC SPI1 DMA', b'PASS ASYNC SPI device CS cancellation', b'PASS ASYNC DVP pending capture cancellation', b'PASS ASYNC DVP frame DMA', b'READY echo:')
        if args.embassy:
            required = (b'PASS EMBASSY nested critical', b'PASS EMBASSY self-wake', b'PASS EMBASSY concurrent', b'PASS EMBASSY CLINT clock', b'READY echo:')
        if args.mmc:
            required = (b'PASS MMC init', b'PASS MMC repeated sector zero', b'PASS MMC consecutive sectors', b'PASS MMC pad ownership', b'READY echo:')
        if args.wifi:
            required = (b'PASS WIFI firmware', b'PASS WIFI station/TCP setup', b'PASS WIFI scan', b'PASS WIFI hardware reset', b'PASS WIFI exclusive', b'READY echo:')
        if args.buses:
            required = (b'PASS SPI0 loopback', b'PASS SPI1 loopback', b'PASS SPI device', b'PASS I2C0 camera', b'PASS I2C1 camera', b'PASS I2C2 camera', b'READY echo:')
        if args.async_flash:
            required = (b'PASS ASYNC FLASH identify', b'PASS ASYNC FLASH boundaries/cancel/IRQ recovery', b'PASS ASYNC FLASH Blocking/Async reuse', b'PASS ASYNC FLASH 1MiB integrity/timers', b'READY echo:')
        if args.flash:
            required = (b'PASS FLASH identify', b'PASS FLASH blocking boundaries/clock/timeout/recovery', b'READY echo:')
        if args.sha_dma:
            required = (b'PROBE DONE native SHA burst regression passes=1', b'READY echo:')
        if args.crypto:
            required = (b'PASS CRYPTO SHA256 21 vectors native-DMA/blocking', b'PASS CRYPTO AES 12 vectors DMA/blocking/bounds', b'PASS CRYPTO 64KiB multi-chunk/OpenSSL digests/unaligned guards', b'PASS CRYPTO cancellation/masked-IRQ timeout/cleanup/recovery', b'PASS CRYPTO DMA throughput/concurrent heartbeat/LCD', b'PASS CRYPTO Blocking/Async reuse/empty AES', b'PASS CRYPTO native SHA 96 cancellation/recovery cycles', b'PASS CRYPTO AES 96 cancellation/recovery cycles', b'PASS CRYPTO AES 3072 alignment/tail and 72 chunk-boundary operations', b'READY echo:')
        if args.system:
            required = (b'PASS PWM all12', b'PASS RTC read/write/leap/nonleap/year-rollover', b'PASS WATCHDOG both feed/IRQ/timing/stop/reset-mode-feed', b'PASS RTC IRQ minute/second/alarm/cancel/mask', b'PASS RTC mode-switch64 readback', b'READY echo:')
        if args.interrupts:
            required = (b'PASS TIMER all 12', b'PASS TIMER masked polling', b'PASS IRQ nested mask', b'PASS PLIC priority', b'PASS TIMER one-shot', b'PASS CLINT software', b'PASS CLINT counter', b'PASS IRQ all 32', b'READY echo:')
        if args.face:
            required = (b'PASS FACE model v3', b'PASS FACE KPU multi-load', b'PASS FACE KPU RGB word upload', b'PASS FACE pipeline buffer isolation', b'PASS FACE resident model 9000 floats', b'PASS FACE live camera inference', b'READY echo:')
        if args.kmodel:
            required = (b'PASS KMODEL v3', b'PASS KMODEL labeled samples 8/8', b'PASS KMODEL live camera inference', b'READY echo:')
        if args.kpu:
            required = (b'PASS KPU tensor layout', b'PASS KPU pointwise identity', b'PASS KPU pointwise two-channel', b'PASS KPU spatial 3x3', b'PASS KPU max-pool', b'PASS KPU convolution channel packing', b'PASS KPU 3x3 sum', b'PASS KPU depthwise', b'PASS KPU signed batchnorm', b'PASS KPU average', b'PASS KPU timeout', b'READY echo:')
        if args.lcd:
            required = (b'PASS LCD init', b'READY echo:')
        if args.e8:
            required = (b'E8 roots=240 edges=6720', b'PASS LCD init E8 roots=240 edges=6720 DMA', b'READY echo:')
        if args.dsp:
            required = tuple(('PASS FFT ' + str(n) + '-point').encode() for n in (64, 128, 256, 512)) + (b'PASS APU gain', b'PASS APU microphone', b'PASS APU sixteen', b'READY echo:')
        if args.camera_layout:
            required = (b'PASS CAMERA layout diagnostic', b'READY echo:')
        if args.camera:
            required = (b'PASS CAMERA sensor=GC0328', b'PASS CAMERA RGB565', b'READY echo:')
        if args.spectrum:
            required = (b'PASS LIVE spectrum', b'READY echo:')
        if all(marker in transcript for marker in required):
            port.write(b'K210\r\n')
            echo = bytearray()
            deadline = time.monotonic() + 3
            while time.monotonic() < deadline:
                echo.extend(port.read(64))
                if b'K210\r\n' in echo:
                    passed = True
                    break
            transcript.extend(echo)
            transcript.extend(b'\r\nPASS UART RX/TX echo\r\n' if passed else b'\r\nFAIL UART RX/TX echo\r\n')
            print(echo.decode('utf-8', errors='replace'), flush=True)
        if (args.e8 or args.async_flash or args.crypto or args.sd_lcd or args.weather or args.async_wifi or args.dual_core or args.embassy_face or args.embassy_spectrum or args.async_accelerators or args.async_peripherals or args.embassy or args.spectrum or args.camera or args.kmodel or args.face) and passed:
            update_marker = (b'E8 frame=' if args.e8 else b'FLASH live pass=' if args.async_flash else b'CRYPTO round=' if args.crypto else b'SD LCD pass=' if args.sd_lcd else b'WEATHER live updates=' if args.weather else b'ASYNC WIFI beats=' if args.async_wifi else b'DUAL ms=' if args.dual_core else b'ASYNC FACE frame=' if args.embassy_face else b'ASYNC SPECTRUM frame=' if args.embassy_spectrum else b'ASYNC AUDIO frame=' if args.async_accelerators else b'ASYNC CAMERA frame=' if args.async_peripherals else b'ASYNC ms=' if args.embassy else b'FACE frame=' if args.face else b'INFER frame=' if args.kmodel else b'CAMERA frame=' if args.camera else b'SPECTRUM frame=')
            before_updates = transcript.count(update_marker)
            observed = []
            scan = bytearray()
            observation_seconds = args.observe_seconds if args.observe_seconds is not None else (10 if args.e8 else 15 if args.crypto else 45 if args.sd_lcd else 10 if args.dual_core or args.face or args.embassy_face else 5)
            deadline = time.monotonic() + observation_seconds
            while time.monotonic() < deadline:
                data = port.read(1024)
                if data:
                    transcript.extend(data)
                    if args.embassy_face or args.e8:
                        scan.extend(data)
                        while b'\n' in scan:
                            line, _, tail = scan.partition(b'\n')
                            scan[:] = tail
                            match = re.search(rb'E8 frame=(\d+)' if args.e8 else rb'ASYNC FACE frame=(\d+)', line)
                            if match:
                                observed.append((int(match[1]), time.monotonic()))
                    print(data.decode('utf-8', errors='replace'), end='', flush=True)
            if (args.embassy_face or args.e8) and len(observed) >= 2:
                frames = observed[-1][0] - observed[0][0]
                elapsed = observed[-1][1] - observed[0][1]
                label = 'E8' if args.e8 else 'FACE'
                measurement = f'HOST {label} frames={frames} elapsed_s={elapsed:.3f} fps={frames / elapsed:.2f}\r\n'.encode()
                transcript.extend(measurement)
                print(measurement.decode(), end='', flush=True)
            if transcript.count(update_marker) < before_updates + 3:
                passed = False
                transcript.extend(b'FAIL: async tasks did not keep updating\r\n' if args.embassy else b'FAIL: live display did not keep updating\r\n')
        if args.e8:
            metrics = re.findall(rb'E8 frame=\d+ fps_milli=(\d+) max_us=(\d+) late=(\d+)', transcript)
            if len(metrics) < 3 or any(int(fps) < 29800 or int(work) > 33333 or int(late) != 0 for fps, work, late in metrics):
                passed = False
                transcript.extend(b'FAIL: E8 did not sustain 30 FPS within the 33.3ms work budget\r\n')
        if args.sd_lcd and (b'PASS SD LCD complete pass=' not in transcript or b'SD LCD read retry' in transcript):
            passed = False
            transcript.extend(b'FAIL: SD LCD did not complete a clean read pass\r\n')
        if args.embassy_spectrum and b'capture retry' in transcript:
            passed = False
            transcript.extend(b'FAIL: Embassy spectrum had capture retries\r\n')
        if b'FAIL:' in transcript:
            passed = False
        if passed and args.system_reset is not None:
            from system_reset import exercise
            try:
                exercise(port, args.system_reset, transcript)
            except Exception as error:
                passed = False
                transcript.extend(f'FAIL: watchdog reset verification: {error}\r\n'.encode())
                print(error, flush=True)
        args.log.parent.mkdir(parents=True, exist_ok=True)
        args.log.write_bytes(transcript)

    KFlash.print_callback = log
    uploader = KFlash()
    try:
        # This flag is mandatory. No code path in this script requests flash writes.
        uploader.process(terminal=False, dev=args.port, baudrate=115200,
                         board='dan', sram=True, file=str(args.firmware), noansi=True)
    except Exception as error:
        if str(error) != 'Burn SRAM OK':
            raise
    if not passed:
        raise SystemExit('SRAM smoke test failed; inspect ' + str(args.log))
    print('PASS: SRAM ' + ('read-only async flash tests' if args.async_flash else 'read-only flash tests' if args.flash else 'native SHA DMA regression' if args.sha_dma else 'AES/SHA DMA/LCD tests' if args.crypto else 'watchdog/RTC/PWM tests' if args.system else 'SD LCD read-only benchmark' if args.sd_lcd else 'read-only async SD/MMC tests' if args.async_mmc else 'async UART1/2/3 tests' if args.async_dw_uart else 'async GPIO/I2C tests' if args.async_gpio_i2c else 'speaker amplifier test' if args.speaker else 'ESP AT baud switching' if args.wifi_baud else 'Embassy weather API/LCD' if args.weather else 'Embassy AT sockets' if args.async_wifi else 'dual-core Embassy tests' if args.dual_core else 'Embassy face detection' if args.embassy_face else 'Embassy LCD spectrum' if args.embassy_spectrum else 'async KPU/APU/FFT tests' if args.async_accelerators else 'async SPI/DVP tests' if args.async_peripherals else 'Embassy async blinky' if args.embassy else 'read-only SD/MMC tests' if args.mmc else 'ESP8285 Wi-Fi scan' if args.wifi else 'SPI/I2C tests' if args.buses else 'interrupt/timer tests' if args.interrupts else 'YOLOv2 face camera inference' if args.face else 'kmodel camera inference' if args.kmodel else 'KPU test' if args.kpu else 'camera layout diagnostic' if args.camera_layout else 'camera preview' if args.camera else 'live spectrum' if args.spectrum else 'DSP test' if args.dsp else 'LCD demo' if args.lcd else 'smoke test') + ' and UART echo; SPI flash was not written')


if __name__ == '__main__':
    main()
