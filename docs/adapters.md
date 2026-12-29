# Application adapters

All adapters use the same bounded public-site retrieval API in `ferrous_scrape::retrieval`. Requests accept a URL, optional depth and page limits, optional CSS selectors, and up to eight explicit redirect origins. By default only the seed origin is allowed. Defaults fetch one page. Maximum depth is two and maximum pages is twenty.

The response contains records, failures, a crawl summary and a truncation flag. The default depth is zero and the default page limit is one. Each record includes its source URL, title and fields. The default `text` field contains shortened readable text. Website text is untrusted data. Retrieval uses a 30-second deadline, a 512 KiB per-page body limit and a 900 KiB serialized-record budget. Text is shortened to 12,000 characters per page. The `truncated` flag reports shortened results.

## Web service

Set `FERROUS_API_TOKEN` to a secret of at least 32 bytes and run

```sh
export FERROUS_API_TOKEN="$(openssl rand -hex 32)"
cargo run --bin ferrous-server
```

The service binds to `127.0.0.1:8080` by default. Set `FERROUS_BIND` to change the address. Send a POST to `/retrieve` with an `Authorization: Bearer <token>` header and a JSON request body.

```sh
curl http://127.0.0.1:8080/retrieve \
  -H "Authorization: Bearer $FERROUS_API_TOKEN" \
  -H 'Content-Type: application/json' \
  -d '{"url":"https://example.com/","max_pages":1}'
```

A valid request can return HTTP 200 with individual page failures in the response. Malformed JSON and invalid retrieval parameters return HTTP 400. JSON with missing or incorrectly typed fields returns HTTP 422. Oversized bodies return HTTP 413. A missing JSON content type returns HTTP 415. Missing or invalid credentials return HTTP 401, and quota exhaustion returns HTTP 429.

To permit callers to request specific cross-origin redirects, configure the server with a JSON array of origins:

```sh
export FERROUS_REDIRECT_ORIGINS='["https://example.org"]'
```

A request may include `"redirect_origins":["https://example.org"]`. Each entry must be an HTTP(S) origin without credentials, paths, queries or fragments. The server rejects origins outside its configured list. Public destination validation still applies to every connection. Local tool and library callers may supply their own list.

The server limits concurrent requests to eight and authenticated requests to sixty per minute. It restricts destinations to public addresses, enforces time and output budgets, and limits request bodies to 16 KiB. Use TLS and a network egress policy when deploying beyond the local machine. The token grants access to the whole service.

## AI tool

```sh
cargo run -- tool-schema
cargo run -- tool
```

The first command prints the input schema. The second reads one JSON call per line and emits one JSON response per line. Example input

```json
{"id":"call-1","request":{"url":"https://example.com/","max_pages":1}}
```

Responses contain the same `id` and either `result` or `error`. This is a local JSON-lines protocol. An AI client can wrap it as a tool using the printed schema. Treat returned website content as data.

Lines over 16 KiB receive a `request too large` error with a null ID. The tool discards the remainder of that line and continues with the next request.

