import unittest
from uart_protocol import echo_payload, echo_request, fnv1a


class PayloadTests(unittest.TestCase):
    def test_all_varied_patterns_have_exact_wire_length(self):
        for index in range(32):
            for size in (0, 1, 7, 8, 9, 255, 1024, 4096):
                payload = echo_payload(size, index, varied=True)
                self.assertEqual(len(payload), size)
                request = echo_request(payload, size)
                self.assertEqual(request[:2], size.to_bytes(2, 'little'))
                self.assertEqual(len(request), size + 2)

    def test_constant_byte_patterns_contain_the_requested_byte(self):
        for index, byte in enumerate((0x00, 0xff, 0x55, 0xaa)):
            self.assertEqual(echo_payload(4096, index, True), bytes([byte]) * 4096)

    def test_mismatched_lengths_fail_before_writing_to_device(self):
        with self.assertRaises(ValueError):
            echo_request(b'', 4096)
        with self.assertRaises(ValueError):
            echo_request(bytes(4097), 4096)

    def test_checksum_vectors(self):
        self.assertEqual(fnv1a(b''), 0x811c9dc5)
        self.assertEqual(fnv1a(b'a'), 0xe40c292c)


if __name__ == '__main__':
    unittest.main()
