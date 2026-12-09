# Krunk for Android: third-party notices

Krunk for Android is MIT-licensed. An APK contains, or is built from, the components below, each
under its own licence. The same list is shown in the app under Settings › About › Open-source
licences (`app/src/main/kotlin/org/krunk/browser/ui/settings/Licenses.kt`); a unit test
(`LicensesTest`) fails when the two differ.

| Component | Licence | What it is | Source |
|---|---|---|---|
| GeckoView | MPL-2.0 | Mozilla's Gecko engine as a library; renders every page | https://mozilla.github.io/geckoview/ |
| Jetpack Compose and AndroidX | Apache-2.0 | User interface toolkit and support libraries | https://developer.android.com/jetpack |
| Kotlin | Apache-2.0 | Standard library and coroutines | https://kotlinlang.org/ |
| JNA (Java Native Access) | Apache-2.0 or LGPL-2.1 | Calls into the shared Rust core | https://github.com/java-native-access/jna |
| UniFFI | MPL-2.0 | Generates the Kotlin bindings of the Rust core | https://mozilla.github.io/uniffi-rs/ |
| rusqlite with bundled SQLite | MIT (SQLite: public domain) | History, bookmarks, settings and tiles | https://github.com/rusqlite/rusqlite |
| Brave adblock-rust | MPL-2.0 | Filter engine of the shared core (not what filters pages on Android) | https://github.com/brave/adblock-rust |
| uBlock Origin | GPL-3.0 | The ad and tracker blocker, by Raymond Hill and contributors | the release named in `ubo.lock` (`UBO_VERSION`, `UBO_XPI`) |
| EasyList and EasyPrivacy | GPL-3.0-or-later or CC BY-SA 3.0 | Filter lists inside uBlock Origin, by the EasyList authors | https://easylist.to/pages/licence.html |
| uBlock filters | GPL-3.0 | uBlock Origin's own lists, by Raymond Hill and the uAssets contributors | https://github.com/uBlockOrigin/uAssets |
| Peter Lowe's ad and tracking server list | McRae General Public License 4.r53 | Ad and tracker hosts, inside uBlock Origin, by Peter Lowe | https://pgl.yoyo.org/adservers/ |
| Online Malicious URL Blocklist (URLhaus) | CC0-1.0 | Addresses that spread malware, inside uBlock Origin; malware-filter project, data by abuse.ch | https://gitlab.com/malware-filter/urlhaus-filter |
| Public Suffix List | MPL-2.0 | Where a site's name ends; inside uBlock Origin and the shared core | https://publicsuffix.org/ |
| SnakeYAML | Apache-2.0 | Part of GeckoView; reads Krunk's engine configuration | https://bitbucket.org/snakeyaml/snakeyaml |
| boringtun | BSD-3-Clause | The WireGuard protocol of the in-browser VPN (protocol state machine only), by Cloudflare; with x25519-dalek (BSD-3-Clause) | https://github.com/cloudflare/boringtun |
| smoltcp | 0BSD | The TCP/IP stack inside the VPN tunnel | https://github.com/smoltcp-rs/smoltcp |
| OpenVPN 3 Core | MPL-2.0 | The OpenVPN client library of the in-browser VPN, used under MPL-2.0 through the openvpn-connect crates (MPL-2.0), vendored with the changes listed in vendor/README.md | https://github.com/OpenVPN/openvpn3 |
| Asio | BSL-1.0 | Networking library inside OpenVPN 3 Core | https://think-async.com/Asio/ |
| LZ4 | BSD-2-Clause | Compression library inside OpenVPN 3 Core (lz4-sys bindings: MIT) | https://github.com/lz4/lz4 |
| rustls and ring | Apache-2.0 OR ISC OR MIT (rustls); Apache-2.0 AND ISC (ring) | TLS and cryptography for OpenVPN's control channel | https://github.com/rustls/rustls |
| webpki-roots | CDLA-Permissive-2.0 | Mozilla's root certificates as a Rust crate, linked with rustls | https://github.com/rustls/webpki-roots |
| Web Compatibility Interventions (`webcompat@mozilla.org`, 0.17.0) | MPL-2.0 | Mozilla's site fixes for Gecko on Android, as Firefox for Android ships it; built-in extension | https://github.com/mozilla-firefox/firefox/tree/main/browser/extensions/webcompat |
| Firefox strip-on-share list (0.17.0) | MPL-2.0 | "Copy clean link": the tracking parameters to remove from shared links (in `libkrunk_ffi.so`) | `assets/strip-on-share/` in the repository |
| Apple password-manager-resources (0.17.0) | MIT | Per-site password rules and shared-login lists compiled into the shared core (used by Krunk for Windows) | https://github.com/apple/password-manager-resources |
| Rust crates of the shared core | MIT or Apache-2.0 unless noted | serde, serde_json, url, psl, RustCrypto argon2 and chacha20poly1305 and the rest of `Cargo.lock` | `../Cargo.lock` |

## uBlock Origin

uBlock Origin is bundled as the project's own signed release file, unpacked and otherwise
untouched: the build downloads the file named in `ubo.lock`, checks its SHA-256, and fails unless
every file in the APK under `assets/extensions/ublock0/` is byte for byte the file from that
release. Version, file address and digest are in `ubo.lock` and nowhere else; the app reads the
version and the address from it at build time.

- Copyright Raymond Hill and the uBlock Origin contributors. Licence: GPL-3.0; its text is in the
  APK as `assets/extensions/ublock0/LICENSE.txt`.
- Source code of exactly this release: the tag of `UBO_VERSION` at https://github.com/gorhill/uBlock.
- Krunk drives it from a separate extension of its own (`assets/extensions/krunk-guard/`, MIT)
  through uBlock Origin's own messages; nothing is written into its files, pages or storage.
- The filter lists inside it keep their own licences (table above). The package's
  `assets/thirdparties/` folders carry the lists' own licence files and headers, and its fonts
  (`css/fonts/`) and libraries (`lib/`) carry theirs.
- Peter Lowe's list is published under the McRae General Public License; its author asks that it
  be used for non-commercial purposes only (see the README next to the list in the package).

## Web Compatibility Interventions (0.17.0)

Mozilla's web-compat add-on is bundled unmodified: the build downloads the Android Components AAR
named in `webcompat.lock` (`org.mozilla.components:feature-webcompat`, the release matching the
pinned GeckoView), checks its SHA-256 and unpacks its `assets/extensions/webcompat/` folder into
the APK at the same path. Version, address and digest are in `webcompat.lock`.

- Copyright Mozilla and contributors. Licence: Mozilla Public License 2.0
  (https://mozilla.org/MPL/2.0/); every file carries its licence header. Source of exactly this
  version: `browser/extensions/webcompat/` at the matching Firefox release tag.
- Krunk installs it as a built-in extension and does not change it. Its own update path (Remote
  Settings) stays off unless "Update automatically" is on.

## In-browser VPN (0.10.0)

The VPN code (`vpn/`, `ffi/src/vpn.rs`) is in `libkrunk_ffi.so`. OpenVPN 3 Core is used under the
Mozilla Public License 2.0 (never its AGPL licence option); its source and Krunk's changes to the
vendored copies of `openvpn-connect` and `openvpn-connect-sys` are in this repository under
`vendor/` (list of changes: `vendor/README.md`, `vendor/openvpn-connect-sys/PATCHES.md`). Asio
(Boost Software License 1.0) and LZ4 (BSD 2-Clause) come with OpenVPN 3 Core; their licence texts
are in `vendor/openvpn-connect-sys/` with its sources. boringtun is © Cloudflare, Inc. (BSD
3-Clause); smoltcp is under the Zero-Clause BSD licence.
