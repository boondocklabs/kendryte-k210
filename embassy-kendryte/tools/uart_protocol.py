"""Deterministic UART diagnostic payloads and byte-accounting helpers."""
import hashlib
import struct


def echo_payload(length, round_index, varied=False):
    if varied and length == 4096:
        pattern = round_index % 8
        if pattern < 4:
            return bytes(([0x00, 0xff, 0x55, 0xaa][pattern],)) * length
        return hashlib.shake_256(struct.pack('<I', round_index)).digest(length)
    return bytes((i * 73 + length) & 255 for i in range(length))


def fnv1a(data):
    result = 0x811c9dc5
    for byte in data:
        result = ((result ^ byte) * 0x01000193) & 0xffffffff
    return result


def echo_request(payload, expected_length):
    if len(payload) != expected_length:
        raise ValueError(f'payload length {len(payload)} differs from declared length {expected_length}')
    return struct.pack('<H', len(payload)) + payload
