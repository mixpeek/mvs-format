"""Recording reverse proxy between every benchmark reader and the S3 store.

Clients point AWS_ENDPOINT_URL at this proxy (path-style addressing). Each request is forwarded to the
upstream store unchanged, including its Host header, so SigV4 signatures still verify. Every request is
logged with its method, key, Range, bytes in each direction and start and end time.

Two knobs shape the link, both changeable at runtime:

  --rtt-ms  first-byte delay added to every request before it is forwarded
  --mbps    bandwidth cap per connection in megabytes per second (0 means no cap), applied to the
            response body and to the request body

Admin endpoints live under /__bench/, a path no S3 bucket can take (bucket names cannot contain '_'):

  GET /__bench/reset                      clear the log
  GET /__bench/stats[?log=1]              totals since the last reset (and the request log)
  GET /__bench/config?rtt_ms=20&mbps=100  change the link shape; returns the current one

"Round trips" counts sequential request waves: a request opens a new wave when it starts after every
earlier request has finished. It is the critical-path depth measured by overlap.
"""

from __future__ import annotations

import argparse
import asyncio
import json
import time
from urllib.parse import unquote

import aiohttp
from aiohttp import web
from yarl import URL

HOP_HEADERS = {
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailers",
    "transfer-encoding",
    "upgrade",
}
CHUNK = 64 * 1024


class State:
    def __init__(self, upstream: str, rtt_ms: float, mbps: float):
        self.upstream = upstream.rstrip("/")
        self.rtt_ms = rtt_ms
        self.mbps = mbps
        self.log: list[dict] = []
        self.session: aiohttp.ClientSession | None = None


def wave_count(log: list[dict]) -> int:
    waves = 0
    latest_end = float("-inf")
    for r in sorted(log, key=lambda r: r["start"]):
        if r["start"] >= latest_end:
            waves += 1
        latest_end = max(latest_end, r["end"])
    return waves


def stats(log: list[dict]) -> dict:
    done = [r for r in log if r.get("end") is not None]
    out = {
        "requests": len(done),
        "gets": sum(1 for r in done if r["method"] == "GET"),
        "heads": sum(1 for r in done if r["method"] == "HEAD"),
        "puts": sum(1 for r in done if r["method"] == "PUT"),
        "posts": sum(1 for r in done if r["method"] == "POST"),
        "deletes": sum(1 for r in done if r["method"] == "DELETE"),
        "lists": sum(1 for r in done if r["method"] == "GET" and r["list"]),
        "bytes_out": sum(r["resp_bytes"] for r in done),
        "bytes_in": sum(r["req_bytes"] for r in done),
        "get_bytes": sum(r["resp_bytes"] for r in done if r["method"] == "GET"),
        "round_trips": wave_count(done),
        "errors": sum(1 for r in done if r["status"] >= 400),
        "in_flight": len(log) - len(done),
    }
    if done:
        out["span_s"] = max(r["end"] for r in done) - min(r["start"] for r in done)
    return out


async def throttle(nbytes: int, mbps: float, t0: float, sent: int) -> None:
    """Sleep until `sent + nbytes` bytes are allowed by a rate of `mbps` MB/s since t0."""
    if mbps <= 0:
        return
    due = t0 + (sent + nbytes) / (mbps * 1e6)
    delay = due - time.monotonic()
    if delay > 0:
        await asyncio.sleep(delay)


async def admin(request: web.Request, st: State) -> web.Response:
    name = request.path[len("/__bench/"):]
    if name == "reset":
        st.log = []
        return web.json_response({"ok": True})
    if name == "stats":
        body = stats(st.log)
        if request.query.get("log"):
            body["log"] = [r for r in st.log if r.get("end") is not None]
        return web.json_response(body)
    if name == "config":
        if "rtt_ms" in request.query:
            st.rtt_ms = float(request.query["rtt_ms"])
        if "mbps" in request.query:
            st.mbps = float(request.query["mbps"])
        return web.json_response({"rtt_ms": st.rtt_ms, "mbps": st.mbps, "upstream": st.upstream})
    return web.json_response({"error": f"unknown admin endpoint {name!r}"}, status=404)


async def handle(request: web.Request) -> web.StreamResponse:
    st: State = request.app["state"]
    if request.path.startswith("/__bench/"):
        return await admin(request, st)

    rec = {
        "method": request.method,
        "key": unquote(request.rel_url.path),
        # Path style: /bucket or /bucket/ with a query is a bucket-level call (LIST and friends).
        "list": request.method == "GET" and not request.rel_url.path.strip("/").partition("/")[2],
        "range": request.headers.get("Range"),
        "req_bytes": 0,
        "resp_bytes": 0,
        "status": 0,
        "start": time.monotonic(),
        "end": None,
    }
    st.log.append(rec)
    rtt_ms, mbps = st.rtt_ms, st.mbps
    try:
        body = await request.read()
        rec["req_bytes"] = len(body)
        if rtt_ms > 0:
            await asyncio.sleep(rtt_ms / 1000.0)
        t_up = time.monotonic()
        await throttle(len(body), mbps, t_up, 0)

        headers = {k: v for k, v in request.headers.items() if k.lower() not in HOP_HEADERS}
        # The client signed the Host it sent us; keep it byte for byte.
        headers["Host"] = request.headers.get("Host", request.host)
        if body or request.method in ("PUT", "POST"):
            headers["Content-Length"] = str(len(body))
        url = URL(st.upstream + request.raw_path, encoded=True)
        async with st.session.request(
            request.method,
            url,
            headers=headers,
            data=body if body else None,
            allow_redirects=False,
            auto_decompress=False,
            skip_auto_headers=("User-Agent", "Accept-Encoding", "Content-Type", "Accept"),
        ) as up:
            resp = web.StreamResponse(status=up.status, reason=up.reason)
            for k, v in up.headers.items():
                if k.lower() in HOP_HEADERS or k.lower() == "content-length":
                    continue
                resp.headers.add(k, v)
            if up.headers.get("Content-Length") is not None:
                resp.content_length = int(up.headers["Content-Length"])
            rec["status"] = up.status
            await resp.prepare(request)
            if request.method != "HEAD":
                t0 = time.monotonic()
                sent = 0
                async for chunk in up.content.iter_chunked(CHUNK):
                    await throttle(len(chunk), mbps, t0, sent)
                    await resp.write(chunk)
                    sent += len(chunk)
                rec["resp_bytes"] = sent
            await resp.write_eof()
            return resp
    except Exception:
        rec["status"] = rec["status"] or 599
        raise
    finally:
        rec["end"] = time.monotonic()


def make_app(upstream: str, rtt_ms: float, mbps: float) -> web.Application:
    app = web.Application(client_max_size=1 << 34)
    app["state"] = State(upstream, rtt_ms, mbps)

    async def on_startup(app: web.Application) -> None:
        conn = aiohttp.TCPConnector(limit=0, force_close=False)
        timeout = aiohttp.ClientTimeout(total=None, sock_read=600)
        app["state"].session = aiohttp.ClientSession(connector=conn, timeout=timeout, auto_decompress=False)

    async def on_cleanup(app: web.Application) -> None:
        await app["state"].session.close()

    app.on_startup.append(on_startup)
    app.on_cleanup.append(on_cleanup)
    app.router.add_route("*", "/{tail:.*}", handle)
    return app


def main() -> None:
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--listen", default="127.0.0.1:9100")
    p.add_argument("--upstream", default="http://127.0.0.1:9000")
    p.add_argument("--rtt-ms", type=float, default=0.0)
    p.add_argument("--mbps", type=float, default=0.0, help="per-connection cap in MB/s, 0 for none")
    a = p.parse_args()
    host, port = a.listen.rsplit(":", 1)
    print(json.dumps({"listen": a.listen, "upstream": a.upstream, "rtt_ms": a.rtt_ms, "mbps": a.mbps}), flush=True)
    web.run_app(make_app(a.upstream, a.rtt_ms, a.mbps), host=host, port=int(port), print=None,
                access_log=None, handler_cancellation=True)


if __name__ == "__main__":
    main()
