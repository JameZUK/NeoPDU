#!/usr/bin/env python3
"""Talk to pxd's REST API from a computer. Run with `python3 -I`. The password is read from a file and never printed.
A user with two-step sign-in can't log in from here: use an API token instead (`--token-file F` in place of
`--user U --pass-file F`; the file holds the `pxd_…` secret, made in Settings › API tokens). Tokens are operator,
viewer or certificate, never admin: admin actions (firmware, users, network…) then need the web UI.

  pxd_api.py [--host H] --user U --pass-file F setup              create the first admin (only while none exists)
  pxd_api.py [--host H] --user U --pass-file F get PATH            e.g. outlets, system, events?since=0
  pxd_api.py [--host H] --user U --pass-file F post PATH [JSON]
  pxd_api.py [--host H] --user U --pass-file F patch PATH JSON
  pxd_api.py [--host H] --user U --pass-file F put PATH JSON
  pxd_api.py [--host H] --user U --pass-file F upload PATH FILE    POST a file as the body, e.g. firmware/upload

PATH is relative to /api/v1/. pxd's certificate is self-signed (made on the unit at first start), so it isn't
verified; pass --pin SHA256 (hex of the DER certificate) to insist on a known one.
"""
import argparse
import hashlib
import http.client
import json
import os
import ssl
import sys


class Api:
    def __init__(self, host: str, pin: str | None, plain: bool = False):
        if plain:  # development: pxd --sim --no-tls
            self.c = http.client.HTTPConnection(host, timeout=30)
        else:
            ctx = ssl.create_default_context()
            ctx.check_hostname = False
            ctx.verify_mode = ssl.CERT_NONE
            self.c = http.client.HTTPSConnection(host, 443, context=ctx, timeout=30)
        self.pin = pin
        self.cookie = None
        self.token = None

    def req(self, method: str, path: str, body=None):
        h = {"X-PXD": "1", "Accept": "application/json"}
        if self.cookie:
            h["Cookie"] = self.cookie
        if self.token:
            h["Authorization"] = "Bearer " + self.token
        data = None
        if isinstance(body, bytes):
            data = body
            h["Content-Type"] = "application/octet-stream"
        elif body is not None:
            data = json.dumps(body).encode()
            h["Content-Type"] = "application/json"
        self.c.request(method, "/api/v1/" + path.lstrip("/"), body=data, headers=h)
        if self.pin and isinstance(self.c, http.client.HTTPSConnection):
            der = self.c.sock.getpeercert(binary_form=True)
            if hashlib.sha256(der).hexdigest() != self.pin.lower():
                raise SystemExit("certificate doesn't match --pin")
        r = self.c.getresponse()
        raw = r.read()
        for k, v in r.getheaders():
            if k.lower() == "set-cookie" and v.startswith("pxd_session="):
                self.cookie = v.split(";", 1)[0]
        try:
            return r.status, json.loads(raw) if raw else None
        except ValueError:
            return r.status, raw.decode(errors="replace")


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--host", default=os.environ.get("PXD_HOST", "pdu"), help="the PDU (default: PXD_HOST, else pdu)")
    ap.add_argument("--user")
    ap.add_argument("--pass-file")
    ap.add_argument("--token-file", help="an API token's secret, in place of --user and --pass-file")
    ap.add_argument("--pin")
    ap.add_argument("--plain", action="store_true", help="plain HTTP, HOST:PORT (pxd --sim --no-tls)")
    ap.add_argument("cmd", choices=["setup", "get", "post", "patch", "put", "delete", "upload"])
    ap.add_argument("path", nargs="?")
    ap.add_argument("body", nargs="?")
    a = ap.parse_args()
    if a.cmd == "upload" and not (a.path and a.body):
        ap.error("upload needs PATH and FILE")
    if not a.token_file and not (a.user and a.pass_file):
        ap.error("give --user and --pass-file, or --token-file")
    api = Api(a.host, a.pin, a.plain)
    if a.token_file:
        if a.cmd == "setup":
            ap.error("setup needs --user and --pass-file")
        with open(a.token_file, encoding="utf-8") as f:
            api.token = f.read().strip()
    else:
        with open(a.pass_file, encoding="utf-8") as f:
            pw = f.read().rstrip("\n")
        cred = {"username": a.user, "password": pw}
        if a.cmd == "setup":
            st, r = api.req("POST", "setup", cred)
            print(st, json.dumps(r))
            return 0 if st == 200 else 1
        st, r = api.req("POST", "auth/login", cred)
        if st != 200 or not api.cookie:
            why = "two-step sign-in is on for this user: use --token-file (not for admin actions)" if isinstance(r, dict) and "second_step" in r else json.dumps(r)
            print("login:", st, why)
            return 1
    if a.cmd == "upload":
        with open(a.body, "rb") as f:
            st, r = api.req("POST", a.path, f.read())
    else:
        body = json.loads(a.body) if a.body else None
        st, r = api.req(a.cmd.upper(), a.path, body)
    print(json.dumps(r, indent=1) if isinstance(r, (dict, list)) else r)
    if api.cookie:
        api.req("POST", "auth/logout")
    return 0 if 200 <= st < 300 else 1


if __name__ == "__main__":
    sys.exit(main())
