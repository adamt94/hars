#!/usr/bin/env python3
"""A stand-in ESPHome Bluetooth proxy with a BTHome sensor near it.

    bluetooth-proxy.py --port 16053 --control 16054

A plaintext ESPHome node on 127.0.0.1 without entities. While hars has it
send advertisements it sends the sensor's every 2 s. Each line sent to the
control port is a command (`echo 'temp 21.5' | nc 127.0.0.1 16054`):

    temp 21.5    the sensor's temperature
    press        its button is pressed, once
    silent       it is out of reach, until the next temp
    drop         the node drops the connection

It prints what hars asks for, one line each. `--key HEX` (32 characters)
encrypts what the sensor sends; that needs Python's `cryptography`.
"""

import argparse
import asyncio
import struct

ADDRESS = 0xA4C1388D18B2
NAMES = {66: "subscribe", 87: "unsubscribe", 127: "mode"}


def varint(n):
    out = b""
    while n > 127:
        out += bytes([n & 127 | 128])
        n >>= 7
    return out + bytes([n])


def number(field, n):
    return varint(field << 3) + varint(n)


def data(field, value):
    value = value.encode() if isinstance(value, str) else value
    return varint(field << 3 | 2) + varint(len(value)) + value


class Proxy:
    def __init__(self, key):
        self.key, self.temp, self.count = key, 21.5, 0
        self.listening, self.writer = False, None

    def send(self, kind, payload=b""):
        if self.writer:
            self.writer.write(b"\0" + varint(len(payload)) + varint(kind) + payload)

    def advertise(self, press=False):
        if not self.listening or self.temp is None:
            return
        self.count += 1
        said = b"\x00" + bytes([self.count % 256])
        said += b"\x02" + struct.pack("<h", round(self.temp * 100))
        said += b"\x3a\x01" if press else b""
        service = b"\xd2\xfc"
        if self.key:
            from cryptography.hazmat.primitives.ciphers.aead import AESCCM

            count = struct.pack("<I", self.count)
            nonce = ADDRESS.to_bytes(6, "big") + service + b"\x41" + count
            sealed = AESCCM(self.key, tag_length=4).encrypt(nonce, said, None)
            said = b"\x41" + sealed[:-4] + count + sealed[-4:]
        else:
            said = b"\x40" + said
        raw = bytes([len(said) + 3, 0x16]) + service + said
        # `sint32`: -60 dBm.
        self.send(93, data(1, number(1, ADDRESS) + number(2, 119) + data(4, raw)))

    async def serve(self, reader, writer):
        async def read():
            n = shift = 0
            while True:
                byte = (await reader.readexactly(1))[0]
                n |= (byte & 127) << shift
                shift += 7
                if byte < 128:
                    return n

        self.writer = writer
        try:
            while True:
                await reader.readexactly(1)
                length, kind = await read(), await read()
                body = await reader.readexactly(length)
                if kind in NAMES:
                    print(NAMES[kind], body.hex(), flush=True)
                if kind == 1:
                    self.send(2, number(1, 1) + number(2, 10) + data(3, "stand-in") + data(4, "proxy"))
                elif kind == 5:
                    self.send(6)
                    break
                elif kind == 7:
                    self.send(8)
                elif kind == 9:
                    self.send(10, data(2, "proxy") + data(3, "AA:BB:CC:DD:EE:01") + data(4, "2026.5.0")
                              + data(6, "esp32dev") + data(13, "Hall proxy") + number(15, 1 | 2 | 32 | 64)
                              + data(18, "AA:BB:CC:DD:EE:03"))
                elif kind == 11:
                    self.send(19)
                elif kind in (66, 87):
                    self.listening = kind == 66
                    # Running, and configured to scan actively.
                    self.send(126, number(1, 2) + number(3, 1))
                    self.advertise()
        except (asyncio.IncompleteReadError, ConnectionError):
            pass
        if self.writer is writer:
            self.writer, self.listening = None, False
        writer.close()

    async def control(self, reader, writer):
        while line := (await reader.readline()).decode().split():
            if line[0] == "temp":
                self.temp = float(line[1])
                self.advertise()
            elif line[0] == "press":
                self.advertise(press=True)
            elif line[0] == "silent":
                self.temp = None
            elif line[0] == "drop" and self.writer:
                self.writer.close()
        writer.close()


async def main():
    args = argparse.ArgumentParser()
    args.add_argument("--port", type=int, default=16053)
    args.add_argument("--control", type=int, default=16054)
    args.add_argument("--key", type=bytes.fromhex)
    args = args.parse_args()
    proxy = Proxy(args.key)
    await asyncio.start_server(proxy.serve, "127.0.0.1", args.port)
    await asyncio.start_server(proxy.control, "127.0.0.1", args.control)
    print("ready", flush=True)
    while True:
        await asyncio.sleep(2)
        proxy.advertise()


asyncio.run(main())
