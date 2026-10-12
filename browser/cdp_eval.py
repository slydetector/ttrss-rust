#!/usr/bin/env python3
"""Minimal CDP driver (no deps): navigate one tab, evaluate JS, print
console messages + page errors + the evaluated value.

Usage: cdp_eval.py <url> <js-expr> [page-id]
"""
import json, sys, time, socket, base64, os, struct, urllib.request

def ws_connect(host, port, path):
    s = socket.create_connection((host, port))
    key = base64.b64encode(os.urandom(16)).decode()
    s.sendall((
        f"GET {path} HTTP/1.1\r\nHost: {host}:{port}\r\nUpgrade: websocket\r\n"
        "Connection: Upgrade\r\n"
        f"Sec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
    ).encode())
    buf = b""
    while b"\r\n\r\n" not in buf:
        buf += s.recv(512)
    head, rest = buf.split(b"\r\n\r\n", 1)
    assert b"101" in head.split(b"\r\n", 1)[0], head[:200]
    return s, rest

def ws_send(s, data):
    b = data.encode()
    hdr = bytearray([0x81])
    n = len(b)
    mask = os.urandom(4)
    if n < 126:
        hdr.append(0x80 | n)
    elif n < 65536:
        hdr.append(0x80 | 126)
        hdr += struct.pack(">H", n)
    else:
        hdr.append(0x80 | 127)
        hdr += struct.pack(">Q", n)
    hdr += mask
    s.sendall(bytes(hdr) + bytes(x ^ mask[i % 4] for i, x in enumerate(b)))

def ws_recv(s, pre):
    # returns (data, leftover)
    buf = pre
    def need():
        nonlocal buf
        while len(buf) < 2:
            buf += s.recv(4096)
        b1, b2 = buf[0], buf[1]
        ln = b2 & 0x7F
        idx = 2
        if ln == 126:
            while len(buf) < 4:
                buf += s.recv(4096)
            ln = struct.unpack(">H", buf[2:4])[0]
            idx = 4
        elif ln == 127:
            while len(buf) < 10:
                buf += s.recv(4096)
            ln = struct.unpack(">Q", buf[2:10])[0]
            idx = 10
        while len(buf) < idx + ln:
            buf += s.recv(65536)
        data = buf[idx:idx + ln]
        buf = buf[idx + ln:]
        return b1, data
    b1, data = need()
    if b1 & 0x0F == 0x8:  # close
        return None, buf
    if b1 & 0x0F != 0x1:  # not text — skip and continue (binary ping etc.)
        return ws_recv(s, buf)[0], buf
    return data.decode("utf-8", "replace"), buf

def main():
    url, js = sys.argv[1], sys.argv[2]
    targets = json.load(urllib.request.urlopen("http://127.0.0.1:9222/json"))
    pages = [t for t in targets if t["type"] == "page"]
    pid = sys.argv[3] if len(sys.argv) > 3 else pages[0]["id"]
    ws_url = next(t["webSocketDebuggerUrl"] for t in pages if t["id"] == pid)
    path = ws_url.split("/devtools/", 1)[1]
    s, pre = ws_connect("127.0.0.1", 9222, "/devtools/" + path)

    mid = 0
    logs, errors = [], []
    def cmd(method, **params):
        nonlocal mid, pre
        mid += 1
        ws_send(s, json.dumps({"id": mid, "method": method, "params": params}))
        while True:
            m, pre = ws_recv(s, pre)
            if m is None:
                return {}
            m = json.loads(m)
            p = m.get("params", {})
            if m.get("method") == "Runtime.consoleAPICalled":
                logs.append("".join(str(a.get("value", a.get("description", ""))) for a in p.get("args", [])))
            elif m.get("method") == "Runtime.exceptionThrown":
                d = p.get("exceptionDetails", {})
                errors.append(str(d.get("exception", {}).get("description", d.get("text", ""))))
            elif m.get("id") == mid:
                return m.get("result", {})
    def pump(seconds):
        nonlocal pre
        end = time.time() + seconds
        while time.time() < end:
            try:
                s.settimeout(0.3)
                m, pre = ws_recv(s, pre)
                if m is None:
                    break
                m = json.loads(m)
                p = m.get("params", {})
                if m.get("method") == "Runtime.consoleAPICalled":
                    logs.append("".join(str(a.get("value", a.get("description", ""))) for a in p.get("args", [])))
                elif m.get("method") == "Runtime.exceptionThrown":
                    d = p.get("exceptionDetails", {})
                    errors.append(str(d.get("exception", {}).get("description", d.get("text", ""))))
            except socket.timeout:
                pass

    cmd("Runtime.enable")
    cmd("Page.navigate", url=url)
    pump(4.0)
    r = cmd("Runtime.evaluate", expression=js, returnByValue=True, awaitPromise=True)
    res = r.get("result", {})
    print("=== console ===")
    for l in logs:
        print(l)
    print("=== page errors ===")
    for e in errors:
        print(e)
    print("=== eval ===")
    print(json.dumps(res.get("value", res), default=str)[:8000])

if __name__ == "__main__":
    main()
