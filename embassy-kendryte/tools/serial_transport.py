"""Single-consumer serial capture, independent of protocol parsing/logging."""
from collections import deque
import threading
import time


class ShortRead(TimeoutError):
    def __init__(self, expected, data):
        self.data = bytes(data)
        super().__init__(f'serial timeout: expected {expected} bytes, received {len(data)}')


class DirectSerial:
    """Diagnostic synchronous reader with the same protocol-facing interface."""
    def __init__(self, port):
        self._port = port
        self.received = 0
        self.high_water = 0

    def read_exact(self, size, seconds=5):
        deadline = time.monotonic() + seconds
        result = bytearray()
        while len(result) < size and time.monotonic() < deadline:
            data = self._port.read(size - len(result))
            self.received += len(data)
            result.extend(data)
        if len(result) != size:
            raise ShortRead(size, result)
        return bytes(result)

    def write_all(self, data):
        write_all(self._port, data)

    def close(self):
        pass


class BufferedSerial(DirectSerial):
    """Continuously drain the serial FD, with an explicit bounded host backlog.

    Only this thread reads the port. Protocol code may pause without leaving
    incoming UART data in USB/TTY queues. Capture errors are never retried away.
    The caller must set a finite port read timeout before starting capture.
    """
    def __init__(self, port, capacity=1024 * 1024):
        super().__init__(port)
        self.capacity = capacity
        self._condition = threading.Condition()
        self._chunks = deque()
        self._queued = 0
        self.received = 0
        self.high_water = 0
        self._error = None
        self._stop = threading.Event()
        self._thread = threading.Thread(target=self._capture, daemon=True)
        self._thread.start()

    def _capture(self):
        try:
            while not self._stop.is_set():
                size = max(1, min(4096, self._port.in_waiting))
                data = self._port.read(size)
                if not data:
                    continue
                with self._condition:
                    if self._queued + len(data) > self.capacity:
                        raise BufferError('host serial capture buffer overflow')
                    self._chunks.append(bytes(data))
                    self._queued += len(data)
                    self.received += len(data)
                    self.high_water = max(self.high_water, self._queued)
                    self._condition.notify_all()
        except Exception as error:
            with self._condition:
                self._error = error
                self._condition.notify_all()

    def read_exact(self, size, seconds=5):
        deadline = time.monotonic() + seconds
        with self._condition:
            while self._queued < size and self._error is None:
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    break
                self._condition.wait(remaining)
            if self._error is not None:
                raise self._error
            result = bytearray()
            count = min(size, self._queued)
            while len(result) < count:
                chunk = self._chunks.popleft()
                take = min(len(chunk), count - len(result))
                result.extend(chunk[:take])
                if take != len(chunk):
                    self._chunks.appendleft(chunk[take:])
            self._queued -= count
        if len(result) != size:
            raise ShortRead(size, result)
        return bytes(result)

    def close(self):
        self._stop.set()
        self._thread.join(timeout=1)
        if self._thread.is_alive():
            raise RuntimeError('serial capture thread did not stop')


def write_all(port, data):
    """Handle partial serial writes without duplicating accepted bytes."""
    remaining = memoryview(data)
    while remaining:
        written = port.write(remaining)
        if written is None or not 0 < written <= len(remaining):
            raise OSError('serial write made no progress')
        remaining = remaining[written:]
