# Express on lumen

A real-world [Express 4](https://expressjs.com) app — CommonJS, with third-party middleware —
running **unmodified** on the lumen runtime.

Unlike the Hono example (which is web-standard `Request`/`Response`), Express is built on Node's
`http.createServer` and the `req`/`res` stream objects, and pulls in a deep dependency tree. lumen
runs it on its `node:http`, which is Node's own HTTP library over lumen's `node:net` sockets, so
`app.listen(3000)` binds a real socket and `curl localhost:3000` works like any Node server.

## What it exercises

- **Express core** — routing, route params (`/users/:id`), query parsing, `res.json`/`res.send`,
  status codes, `ETag` generation, the 404 fall-through.
- **`morgan`** — request logging middleware, writing the `tiny` format (with real response times)
  to `process.stdout`.
- **`cors`** — sets `Access-Control-*` headers, including the `OPTIONS` preflight.
- **`express.json()`** — parses JSON request bodies (via `body-parser` → `raw-body` → `iconv-lite`).

Behind the scenes this drove a lot of `node:` compatibility: `http`, `events`, `stream`, `util`,
`crypto` (the `etag` hash), `querystring`, `url`, `net`, `assert`, `string_decoder`, plus
`Buffer`, `process.stdout`/`hrtime`, and `Error.captureStackTrace`. See
`crates/lumen-node/src/js/` for the implementations.

## Run

```sh
npm install
cargo build --release -p lumen-cli        # from the repo root

../../target/release/lumen-cli server.js  # http://localhost:3000
```

Then, in another terminal:

```sh
curl localhost:3000/
curl localhost:3000/users/42
curl "localhost:3000/search?q=lumen&page=2"
curl -X POST localhost:3000/echo -H 'content-type: application/json' -d '{"hi":"there"}'
curl -i localhost:3000/teapot          # 418, custom header
curl -i -X OPTIONS localhost:3000/ -H 'Origin: http://example.com' \
     -H 'Access-Control-Request-Method: POST'   # CORS preflight
```

- `app.js` — the Express app (routes, middleware).
- `server.js` — `app.listen(port)`.
