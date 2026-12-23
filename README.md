# Plainstats

Lightweight self-hosted analytics for apps and games. One Rust binary, one SQLite file.

Plainstats accepts events in the format of the [TelemetryDeck ingest API v3](https://docs.telemetrydeck.com/ingest/v3/), so it works with TelemetryDeck SDKs that use this version and support a custom server, such as [telemetrydeck-godot](https://github.com/enotcode/telemetrydeck-godot).

**Status:** early development. It shows players, sessions and new installs per day, and events live as they arrive.

## Run it

Requires [Rust](https://rustup.rs).

```sh
cp .env.example .env # then set a password in it
cargo run --release
```

Open http://127.0.0.1:8080 and log in with the user name and password from `.env`. Under **My apps**, add an app with a name and a namespace such as `com.example`. Its page shows the keys to copy into your SDK: app ID, namespace and base URL.

## Settings

Set them in the file `.env` in the directory you start Plainstats from, or as environment variables, which take precedence.

| Variable | Default | |
|---|---|---|
| `PLAINSTATS_USER` | `admin` | User name for the dashboard |
| `PLAINSTATS_PASSWORD` | | Password for the dashboard, required |
| `PLAINSTATS_ADDRESS` | `127.0.0.1:8080` | Address and port to listen on |
| `PLAINSTATS_DATABASE` | `plainstats.db` | Path of the SQLite file |

## Before you put it on the internet

- Run it behind a reverse proxy with HTTPS, such as Caddy. Otherwise the password is sent unencrypted.
- Use a long random password. Wrong ones are answered slowly, but can be tried without limit.
- Limit the request rate of `/v3/` in the proxy. The protocol has no authentication, so everyone who knows the address and the keys of an app can send events. The keys are part of every released app.
- Keep the `Host` header and set `X-Forwarded-Proto`, as Caddy does. Otherwise the dashboard may reject changes or show a wrong base URL.
- Do not redirect `/v3/`: SDKs may lose events.

## Good to know

- Events are only accepted from apps you have added. They are recognized by their app ID. Others are answered with status 404, for which SDKs may drop the events.
- The namespace of an app groups it with others in the dashboard. You can change it at any time: events from released versions with the old one are still accepted.
- A login lasts 30 days. Changing the user name or password ends all of them.
- Deleting an app deletes its events too.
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
