#!/usr/bin/env python3
"""Fetch real, successful mainnet transactions touching a venue program and
save them as decoder fixtures (raw `getTransaction` JSON, encoding=json).

Offline helper, never used by the hot path.
Usage: fetch_fixtures.py <venue_dir_name> <program_id> [count] [--rpc URL] [--need DISC_HEX,...]
"""
import argparse, base64, json, os, sys, time, urllib.request

def rpc(url, method, params):
    body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).encode()
    for attempt in range(6):
        try:
            req = urllib.request.Request(url, body, {"content-type": "application/json"})
            with urllib.request.urlopen(req, timeout=30) as r:
                d = json.load(r)
            if "error" in d:
                if d["error"].get("code") == 429:
                    raise RuntimeError("429")
                return None
            return d["result"]
        except Exception:
            time.sleep(1.5 * (attempt + 1))
    return None

def b58decode(s):
    alphabet = "123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz"
    n = 0
    for c in s:
        n = n * 58 + alphabet.index(c)
    full = n.to_bytes((n.bit_length() + 7) // 8, "big") if n else b""
    pad = len(s) - len(s.lstrip("1"))
    return b"\x00" * pad + full

def touches(tx, program, discs):
    msg = tx["transaction"]["message"]
    keys = msg["accountKeys"] + tx["meta"].get("loadedAddresses", {}).get("writable", []) + tx["meta"].get("loadedAddresses", {}).get("readonly", [])
    ixs = list(msg["instructions"])
    for inner in tx["meta"].get("innerInstructions") or []:
        ixs += inner["instructions"]
    for ix in ixs:
        if keys[ix["programIdIndex"]] != program:
            continue
        data = b58decode(ix["data"])
        if not discs or any(data.startswith(d) for d in discs):
            return True
    return False

def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("venue"); ap.add_argument("program"); ap.add_argument("count", type=int, nargs="?", default=12)
    ap.add_argument("--rpc", default=os.environ.get("RPC_URL", "https://api.mainnet-beta.solana.com"))
    ap.add_argument("--need", default="", help="comma list of hex instruction-data prefixes; at least one must appear")
    ap.add_argument("--out", default=os.path.join(os.path.dirname(__file__), "..", "fixtures"))
    a = ap.parse_args()
    discs = [bytes.fromhex(h) for h in a.need.split(",") if h]
    out = os.path.join(a.out, a.venue); os.makedirs(out, exist_ok=True)
    have = len([f for f in os.listdir(out) if f.endswith(".json")])
    before = None; saved = 0
    while have + saved < a.count:
        params = {"limit": 50}
        if before: params["before"] = before
        sigs = rpc(a.rpc, "getSignaturesForAddress", [a.program, params]) or []
        if not sigs: break
        before = sigs[-1]["signature"]
        for s in sigs:
            if s.get("err") is not None: continue
            tx = rpc(a.rpc, "getTransaction", [s["signature"], {"encoding": "json", "maxSupportedTransactionVersion": 0, "commitment": "confirmed"}])
            time.sleep(0.25)
            if not tx or tx["meta"].get("err") is not None or not touches(tx, a.program, discs): continue
            with open(os.path.join(out, s["signature"][:16] + ".json"), "w") as f:
                json.dump(tx, f, indent=1)
            saved += 1
            print(a.venue, s["signature"], file=sys.stderr)
            if have + saved >= a.count: break
    print(f"{a.venue}: saved {saved}")

if __name__ == "__main__":
    main()
