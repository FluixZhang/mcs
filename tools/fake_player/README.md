# fake_player

A small Rust Minecraft Java client for the MCS Bridge validation worker. It logs one offline player into the isolated loopback game server. It does not inject Bridge events, connect to user-supplied hosts, authenticate accounts, follow transfers or simulate a world. `md5` is used only to derive the Java offline player UUID, not for authentication.

```sh
cargo build --locked --manifest-path tools/fake_player/Cargo.toml
tools/fake_player/target/debug/fake_player PORT MC_VERSION USERNAME CHAT_TOKEN
```

The CLI, controller commands, server settings, supported releases and test instructions are documented in [the validation guide](../validation-player/README.md).

## Maintaining the wire tables

- `src/protocol.rs` maps exact releases to wire versions and handles the configuration/play packets required by the probe. `src/protocol/ids.rs` holds direction- and state-specific packet IDs. The first column is wire 763, not the first release name: multiple patch releases share a wire version.
- For 763–774, the reference is [PrismarineJS/minecraft-data](https://github.com/PrismarineJS/minecraft-data) (npm `minecraft-data@3.119.0`, Java/PC `protocol.json` mappings and field layouts). For 775–777, compare Mojang's release server packet registrations and the existing Bridge loopback parity client in `mc-bridge/bridge-fabric/tests/offline_player.py`. Neither reference is linked or executed by the Rust binary.
- For a new release, verify the official wire version and packet layouts before adding an alias. If the wire changed, check both directions: login/configuration, first and subsequent teleports, private `/tell`, ordinary unsigned chat, keepalives, health/death and respawn. Add independent socket fixture expectations and run a disposable real-server smoke test. Do not enable a future `26.x` release by prefix matching.
