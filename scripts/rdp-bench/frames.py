"""Pipe-only decoding and independent reference checks. No display APIs."""
import io
import struct
from time import perf_counter as clock
from PIL import Image
from build import check


def row(x):
    return b"".join(bytes((52 if x+i < 960 else 194, 122, 81, 255)) for i in range(128))


REF = {(x,y): row(x)*min(128,1080-y) for x in range(0,1920,128) for y in range(0,1080,128)}
BLACK = bytes((0,0,0,255))*128*128


def echo(n):
    base = REF[256,0]
    patch = bytes((n,33,201,255))*32
    return (patch+base[128:512])*32 + base[32*512:]


def strip(n, i):
    if not n:
        return REF[0,0][:4096]
    return b"".join(bytes((n%256,n//256,48 if (i+n+j)%4 else 240,255))*32
                    for j in range(4))*8


class Frames:
    def __init__(self):
        self.seq = self.full = self.n = self.changes = 0
        self.tiles = {}
        self.markers = [0]*16
        self.complete = set()
        self.decode = self.verify = 0
        self.png = self.raw = 0

    def apply(self, data, phase, expected=0):
        t = clock()
        v, epoch, seq, base, full, count = struct.unpack_from("<6I", data)
        check((v,epoch,seq,base) == (1,1,self.seq+1,self.seq), "frame order")
        check(full == int(not self.seq) and 1 <= count <= len(REF) and
              (not full or count == len(REF)), "frame coverage or repeated full")
        self.full += full
        self.seq = seq
        offset, batch = 24, {}
        for _ in range(count):
            x,y,w,h,codec,size = struct.unpack_from("<6I", data, offset)
            offset += 24
            pos = x,y
            check(pos in REF and pos not in batch and w == 128 and h == min(128,1080-y)
                  and 0 < size <= w*h*4 and offset+size <= len(data), "tile geometry")
            buf = data[offset:offset+size]
            offset += size
            if codec == 1:
                with Image.open(io.BytesIO(buf), formats=["PNG"]) as image:
                    check(image.size == (w,h), "PNG dimensions")
                    buf = image.convert("RGBA").tobytes()
                self.png += 1
            else:
                check(codec == 0 and size == w*h*4, "raw size")
                self.raw += 1
            batch[pos] = buf
        check(offset == len(data), "payload length")
        decoded = clock()
        self.decode += decoded-t
        changed = False
        for pos, buf in batch.items():
            old = self.tiles.get(pos)
            changed |= old != buf
            if phase == "login":
                # Each RDP strip is two complete rows, followed by opaque black.
                if buf != REF[pos]:
                    end = buf.find(BLACK[:1024])
                    check(end >= 0 and end%1024 == 0 and buf[:end] == REF[pos][:end]
                          and buf[end:] == BLACK[:len(buf)-end] and
                          (old is None or old[end:] == buf[end:]), "invalid initial pixels")
            elif phase == "input" and pos == (256,0):
                check(buf == echo(expected) or buf == old, "wrong input marker")
            elif phase == "scroll" and pos == (0,0):
                for i in range(16):
                    block = buf[4096*i:4096*(i+1)]
                    n = 0 if block == strip(0,i) else int.from_bytes(block[:2], "little")
                    check(self.markers[i] <= n <= 1800 and block == strip(n,i), "scroll pixels")
                    self.markers[i] = n
                check(self.markers == sorted(self.markers, reverse=True), "strip order")
                if self.markers[-1] and self.markers[0] == self.markers[-1]:
                    self.complete.add(self.markers[0])
            else:
                check(buf == old, "unexpected changed area")
        self.tiles.update(batch)
        self.changes += changed
        self.verify += clock()-decoded
        return seq

    def final(self):
        expected = dict(REF)
        expected[256,0] = echo(100)
        expected[0,0] = b"".join(strip(1800,i) for i in range(16))
        check(self.tiles == expected, "final desktop mismatch")
