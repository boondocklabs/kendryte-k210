"""Transport regressions; no board, serial package or kflash required."""
import threading
import unittest
from serial_transport import BufferedSerial, ShortRead, write_all


class Port:
    def __init__(self):
        self.buffer = bytearray()
        self.condition = threading.Condition()
        self.drained = threading.Event()
        self.output = bytearray()

    @property
    def in_waiting(self):
        with self.condition:
            return len(self.buffer)

    def feed(self, data):
        with self.condition:
            if self.buffer:
                raise AssertionError('emulated small serial queue not drained')
            self.drained.clear()
            self.buffer.extend(data)
            self.condition.notify_all()
        if not self.drained.wait(1):
            raise AssertionError('serial capture did not drain input')

    def read(self, n):
        with self.condition:
            if not self.buffer:
                self.condition.wait(0.01)
            data = bytes(self.buffer[:n])
            del self.buffer[:n]
            if not self.buffer:
                self.drained.set()
            return data

    def write(self, data):
        n = min(3, len(data))
        self.output.extend(data[:n])
        return n


class TransportTests(unittest.TestCase):
    def test_capture_drains_while_protocol_consumer_is_paused(self):
        port = Port()
        capture = BufferedSerial(port)
        try:
            for i in range(32):
                port.feed(bytes([i]) * 8)
            expected = b''.join(bytes([i]) * 8 for i in range(32))
            self.assertEqual(capture.read_exact(256), expected)
            self.assertEqual(capture.received, 256)
        finally:
            capture.close()

    def test_short_read_preserves_partial_data_and_next_read(self):
        port = Port()
        capture = BufferedSerial(port)
        try:
            port.feed(b'abc')
            with self.assertRaises(ShortRead) as error:
                capture.read_exact(5, 0.03)
            self.assertEqual(error.exception.data, b'abc')
            port.feed(b'def')
            self.assertEqual(capture.read_exact(3), b'def')
        finally:
            capture.close()

    def test_host_buffer_overflow_is_explicit(self):
        port = Port()
        capture = BufferedSerial(port, capacity=4)
        try:
            port.feed(b'12345678')
            with self.assertRaises(BufferError):
                capture.read_exact(8)
        finally:
            capture.close()

    def test_partial_writes_do_not_duplicate_bytes(self):
        port = Port()
        write_all(port, b'0123456789')
        self.assertEqual(port.output, b'0123456789')

    def test_zero_progress_write_fails(self):
        port = Port()
        port.write = lambda data: 0
        with self.assertRaises(OSError):
            write_all(port, b'x')


if __name__ == '__main__':
    unittest.main()
