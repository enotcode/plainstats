# Plainstats

Lightweight self-hosted analytics for apps and games. One Rust binary, one SQLite file.

Plainstats accepts events in the format of the [TelemetryDeck ingest API v3](https://docs.telemetrydeck.com/ingest/v3/), so it works with TelemetryDeck SDKs that use this version and support a custom server, such as [telemetrydeck-godot](https://github.com/enotcode/telemetrydeck-godot).

**Status:** early development. It shows players, sessions and new installs per day, and events live as they arrive.

## Run it

Requires [Rust](https://rustup.rs).

```sh
PLAINSTATS_PASSWORD=change-me PLAINSTATS_NAMESPACE=com.example cargo run --release
```

Open http://127.0.0.1:8080 and log in with any user name and your password. Then set the base URL of your SDK to `http://127.0.0.1:8080` and its namespace to `com.example`.

## Settings

| Variable | Default | |
|---|---|---|
| `PLAINSTATS_PASSWORD` | | Password of the dashboard, required |
| `PLAINSTATS_NAMESPACE` | `default` | Events for other namespaces are rejected with an error |
| `PLAINSTATS_ADDRESS` | `127.0.0.1:8080` | Address and port to listen on |
| `PLAINSTATS_DATABASE` | `plainstats.db` | Path of the SQLite file |

## Before you put it on the internet

- Run it behind a reverse proxy with HTTPS, such as Caddy. Otherwise the password is sent unencrypted.
- Limit the request rate of `/v3/` in the proxy. The protocol has no authentication, so everyone who knows the address can send events.
- Do not redirect `/v3/`: SDKs may lose events.

## Good to know

- Apps appear as soon as they send their first event.
- A batch that is sent twice is stored once.
- Days are in UTC, by the clock of the device.
- New installs are counted from the event `TelemetryDeck.Acquisition.newInstallDetected`. If you add an SDK to a game that is already released, existing players look new once.
- Test events are never mixed into the overview: switch the mode to see them.
- User identifiers are hashed again with a random salt. The salt is in the database: if you lose the file, returning users look new.
- Plainstats does not store IP addresses, but your proxy may log them.
- Requests may be up to 10 MB. Larger ones are answered with status 413, for which SDKs may drop the events.

## Development

```sh
cargo test
npm install && npm run css # only after changing templates/ or styles/
```

## Disclaimer

This project is not affiliated with [TelemetryDeck](https://github.com/TelemetryDeck). It includes [htmx](https://htmx.org), licensed under the Zero-Clause BSD license, and [uPlot](https://github.com/leeoniya/uPlot), licensed under the [MIT license](assets/uplot.LICENSE).

## License

[MIT](LICENSE)
