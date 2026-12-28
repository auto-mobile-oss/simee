#!/usr/bin/env python3
"""Which shared events a Metal 4 queue can't signal: lost.py [EVENTS] (default 7000, a few seconds).

Keeps EVENTS events, tells one Metal 4 queue to signal each, and counts the signals that never arrive by the 16 KB
page the event's value is in (`IOSurfaceSharedEvent`'s `_signaledValue`; every process's events share these pages,
2,048 to a page). Then the same signals from a Metal 3 queue. Metal through the Objective-C runtime: nothing to build."""
import ctypes, sys, time

U64, PTR, PAGE = ctypes.c_uint64, ctypes.c_void_p, 16384


class Metal:
    def __init__(self, api=4):
        self.objc = ctypes.CDLL("/usr/lib/libobjc.dylib")
        metal = ctypes.CDLL("/System/Library/Frameworks/Metal.framework/Metal")
        self.objc.sel_registerName.restype, self.objc.sel_registerName.argtypes = PTR, [ctypes.c_char_p]
        self.objc.objc_autoreleasePoolPush.restype = PTR
        self.objc.objc_autoreleasePoolPush()
        metal.MTLCreateSystemDefaultDevice.restype = PTR
        self.api, self.device = api, metal.MTLCreateSystemDefaultDevice()

    def send(self, to, selector, *args, types=(), returns=None):
        call = ctypes.CFUNCTYPE(returns, PTR, PTR, *types)(ctypes.cast(self.objc.objc_msgSend, PTR).value)
        return call(to, self.objc.sel_registerName(selector.encode()), *args)

    def new(self, selector):
        return self.send(self.device, selector, returns=PTR)

    def queue(self):
        return self.new("newMTL4CommandQueue" if self.api == 4 else "newCommandQueue")

    def event(self):
        return self.new("newSharedEvent")

    def signal(self, queue, event):
        """Tells the queue to signal `event`; Metal 3 has that in a command buffer."""
        if self.api == 4:
            return self.send(queue, "signalEvent:value:", event, 1, types=(PTR, U64))
        buffer = self.send(queue, "commandBuffer", returns=PTR)
        self.send(buffer, "encodeSignalEvent:value:", event, 1, types=(PTR, U64))
        self.send(buffer, "commit")


def slot(metal, event):
    """The address of the event's value in this process."""
    get = metal.objc.object_getInstanceVariable
    get.restype, get.argtypes = PTR, [PTR, ctypes.c_char_p, ctypes.POINTER(PTR)]
    value = PTR()
    return value.value if get(event, b"_signaledValue", ctypes.byref(value)) else 0


def main():
    count = int(sys.argv[1]) if len(sys.argv) > 1 else 7000
    four, three = Metal(4), Metal(3)
    queue, old = four.queue(), three.queue()
    pages = {}
    for _ in range(count):
        event = four.event()
        four.signal(queue, event)
        pages.setdefault(slot(four, event) // PAGE, []).append(event)
    reached = lambda e: four.send(e, "signaledValue", returns=U64) >= 1
    time.sleep(2)
    print("| Page | Events kept in it | Never signaled by Metal 4 | Of those, by Metal 3 |\n| --- | --- | --- | --- |")
    for n, events in enumerate(pages.values()):
        lost = [e for e in events if not reached(e)]
        tried = lost[:60]
        for e in tried:
            three.signal(old, e)
        time.sleep(0.5)
        print(f"| {n + 1} | {len(events)} | {len(lost)} | {f'{sum(map(reached, tried))} of {len(tried)} tried' if tried else '-'} |")


if __name__ == "__main__":
    main()
