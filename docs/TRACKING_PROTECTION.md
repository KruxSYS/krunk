# Tracking protection in Krunk

A short research note (Krunk 0.6.0) on what the main browsers do against tracking, what Krunk
does, and what the Standard / Strict / Custom levels in Settings → Privacy map to.

## What the others do

**Firefox – Enhanced Tracking Protection (ETP).** Three levels. *Standard* blocks social-media
trackers, cross-site tracking cookies (Total Cookie Protection: every site gets its own cookie
jar), cryptominers and known fingerprinters, and strips known tracking parameters from URLs
(Query Parameter Stripping); it also runs bounce-tracking protection (sites that are only ever
seen as a redirect hop and were never interacted with lose their storage after a while). *Strict*
adds all third-party tracking content (the Disconnect "tracking" list), suspected fingerprinters
and the stricter query stripping, at the cost of broken sites. *Custom* lets the user pick each
part. Per-site exceptions come from the shield in the address bar. Lists: Disconnect's entity and
tracking lists (CC BY-NC-SA 4.0 – not usable in a product without a licence).

**Brave – Shields.** On by default for every site: ad and tracker blocking from EasyList,
EasyPrivacy, uBlock Origin's filters and Brave's own lists, third-party cookie blocking, a
farbling-based fingerprint randomisation (canvas, audio, WebGL, fonts…), bounce-tracking
mitigation (de-bouncing known trackers' redirect URLs and clearing their storage), query
parameter stripping (a fixed list: `fbclid`, `gclid`, `mc_eid`, `utm_*` and more), and
referrer trimming to the origin for cross-site requests. Aggressive mode adds first-party ad
blocking and stricter fingerprint protection. Exceptions per site from the shield panel.

**Chrome.** No tracker blocking; third-party cookies are being phased out behind opt-in
"Tracking protection" and partitioned (CHIPS). Privacy Sandbox APIs replace cross-site
cookies for ads. Referrer policy defaults to `strict-origin-when-cross-origin`. There is no
query stripping and no fingerprinting list (only the "Fingerprinting protection" in Incognito
of recent versions, which blocks a short list of scripts). Site-level controls exist but there
is no "level" switch.

## What Krunk does (0.6.0)

Krunk's blocking engine is uBlock Origin's rules (the `adblock` crate) over EasyList,
EasyPrivacy, uBO's own lists, uBO's unbreak and quick-fixes lists and the badware list, plus
cosmetic filtering and uBO's scriptlets, with a per-site shield switch. Settings → Privacy →
Tracking protection adds a level on top (`core::protection`):

| Feature | Standard (default) | Strict | Custom |
|---|---|---|---|
| Ad and tracker lists | the lists above (the user's choice on krunk://adblock) | the same | the same |
| Cryptomining | the **NoCoin** list (MIT), added to the engine | the same | on/off |
| Fingerprinting | EasyPrivacy's rules only | plus **Krunk's fingerprinting list** (`assets/filters/krunk-fingerprinting.txt`: FingerprintJS and its CDNs, ThreatMetrix, iovation, Sardine, SEON, Castle, DataDome, Ravelin, Riskified, Forter, Sift, …) | on/off |
| Third-party cookies | blocked for **known trackers**: a third-party request to a host the privacy lists block (`\|\|host^` rules of EasyPrivacy and uBO privacy, ≈ 47 000 hosts, subdomains included) sends and stores no cookies | blocked for **all** third parties (the cookie filter at once; `document.cookie` through Chromium's `--test-third-party-cookie-phaseout` switch after a restart) | off / trackers / all |
| Tracking parameters | `utm_*`, `pk_*`, `piwik_*`, `mtm_*`, `hmb_*`, `fbclid`, `gclid`, `gclsrc`, `dclid`, `gbraid`, `wbraid`, `msclkid`, `yclid`, `twclid`, `ttclid`, `igshid`, `igsh`, `li_fat_id`, `mc_cid`, `mc_eid`, `mkt_tok`, `_hsenc`, `_hsmi`, `__hssc`, `__hstc`, `__hsfp`, `hsctatracking`, `oly_*`, `vero_*`, `_openstat`, `wickedid`, `rb_clickid`, `s_cid`, `_ga`, `_gl`, `ref_src`, `ref_url`, `srsltid` (and `si` on YouTube/Spotify links) stripped from top-level navigations (`core::urlclean`) | the same | on/off |
| Referrer | every cross-site request carries only the **origin** (`https://news.example/`), whatever the page's referrer policy says (`unsafe-url`, `no-referrer-when-downgrade`); same-site requests are untouched | **no Referer** on cross-site requests | page's choice (the engine default, `strict-origin-when-cross-origin`, already sends only the origin cross-origin) / origin / none |
| Bounce trackers | since 0.36.0 classified like Firefox and Chromium (see "Bounce tracking (0.36.0)" below): a site that bounced the user on (redirect or self-navigating page), stored a cookie or data on the way and got no user interaction in 45 days loses its cookies and storage, checked **hourly** after a 1-hour grace (Settings shows the count; "Clean now") | the same | on/off |
| Exceptions | the shield popup's site switch turns the lists, the cookie policy and the referrer trimming off for that site (parameter stripping happens before the site is known) | the same | the same |

Everything applies live except the "all third-party cookies" script switch (restart).
Settings from 0.5 migrate: the default toggles become Standard; a changed toggle becomes a
Custom configuration with the same effect.

## Bounce tracking (0.36.0)

Firefox's Bounce Tracking Protection and Chromium's BTM (formerly DIPS) purge sites that act as
a stop on the way somewhere else, stored an identifier there and are never used by the user.
Krunk does the same in `core::protection::Bounces` and `app/src/browser/bounce.rs`:

- **Bounces.** *Server*: a top-level request answered with a redirect to another site (the IO
  thread's `on_resource_redirect`). *Client*: a top-level navigation to another site, without a
  user gesture, within 10 s of the page's commit, not started by Krunk (address bar, back and
  forward, reload, a tab it opened; `core::protection::Leaving`).
- **Stateful.** The hop's answer stored a cookie (CEF's cookie filter, `can_save_cookie` for the
  main-frame request), or the bounce page wrote `document.cookie`, `localStorage`,
  `sessionStorage` or a new IndexedDB database (`ui/inject/bounce.js` compares with what was
  there when the document started, a few times in the first 10 s and when the page is left; it
  changes nothing on the page). Stateless hops are watched but never classified.
- **User activation** of a site, kept 45 days: a key pressed while one of its pages has the
  focus, a link, popup or new tab opened from it with a user gesture, and the first trusted
  `pointerdown` in a document (`bounce.js`; synthetic events do not count). On the first run of
  0.36.0 every site of the last 45 days of history counts as activated, so nothing in use is
  purged by the change.
- **Classification and purge.** Stateful, no activation in 45 days, last bounce at least an hour
  ago → `bounce: tracker site=… kind=server|client state=cookie|storage` in krunk.log (the site
  only, never an address), then cookies and storage of the site are cleared. The check runs
  hourly at every level (Standard and Strict; Custom has the on/off switch). Never purged: bot
  checks and sign-in providers (`core::challenge::bounce_exempt`) and sites on the shield's
  allowlist. Private tabs record nothing.
- **State.** The `bounces` key-value entry keeps `hops`, `activation`, `stateful` and
  `activationSeeded`; the new fields have serde defaults, so 0.35.0's JSON parses.
- **Testing.** `--bounce-test-seconds=N` makes the grace, the purge interval and the bounce timer
  N seconds.

**The engine's own BTM.** CEF 156 contains Chromium's content-layer BTM (`content/browser/btm/`,
feature `DIPS`, on by default; 45-day TTL, 1-hour grace and timer). A spike on the test VM (0.36.0,
`.pipeline/evidence-0.36.0/btm-spike.md`) found it on and recording under Standard: it kept its
own database of bounces (including Krunk's own `krunk.invalid` origin) and its timer ran. From
the source it deletes only while third-party cookies are blocked (`btm_service_impl.cc`:
`!are_3pcs_generally_enabled`), that is only under Krunk's Strict level; it ignores Krunk's
bot-check, sign-in and shield exemptions, and with Krunk's `--log-severity=warning` it logs
nothing per site. So Krunk switches it off at every level (`DIPS` in
`core::settings::DISABLED_FEATURES`, one merged `--disable-features` switch) and its own
detection is the only mechanism.

## Clean links and HTTPS-First (0.35.0)

- **Copy clean link** (`core/src/cleanlink.rs`): a copied link loses the navigation list's
  parameters (above) and those of Firefox's strip-on-share list
  (`assets/strip-on-share/StripOnShare.json`, MPL-2.0, pinned in `strip-on-share.lock`; 254
  parameters, global and per site). Stripping on share can go further than on navigation, since
  no page can break. Firefox's LGPL list is not used.
- **HTTPS-First** (`core/src/https_first.rs`): every top-level `http://` navigation to a public
  host is tried over https first, with a fallback to http after a connection or certificate
  error, a redirect back to http, or no answer within 2.2 s (Firefox's
  `dom.security.https_only_fire_http_request_background_timer_ms`). Exceptions are remembered
  per session, and permanently after a fallback in a second session; they are site data.

## Embedded content (0.28.0)

Code: `core/src/embeds.rs` (pure, unit-tested), hooked into `TabPolicy::check`
(`app/src/browser/blocking.rs`).

- **Video players get the origin on Strict.** Strict sends no `Referer` cross-site, and some
  players refuse to play without one (YouTube's "error 153"). A cross-site sub-frame
  document to a video embed host (`VIDEO_EMBED_HOSTS`: YouTube incl. youtube-nocookie,
  ytimg and googlevideo, Vimeo, Dailymotion, Twitch's player, Google Maps embeds, Spotify
  and SoundCloud players), and every request whose initiator is such a host, gets the
  origin referrer, which is what Chrome sends by default. Everything else on Strict still
  gets none; Standard and the engine default are unchanged. (Initiators are origins, so
  hosts listed with a path, like `google.com/maps/embed`, count only as frame addresses.)
- **Social media embeds are click-to-load** ("Click-to-load social media embeds", Settings
  key `protection.socialEmbeds`; on in Strict, off in Standard, the user's choice in
  Custom). A third-party sub-frame document to a social embed host (`SOCIAL_EMBED_HOSTS`:
  Facebook `/plugins/`, Twitter/X platform and syndication, Instagram `…/embed`, TikTok,
  LinkedIn `/embed`, Disqus, embed.reddit.com) is not sent: the frame shows a placeholder.
  Like Firefox's SmartBlock placeholders, a filter list blocking a third-party frame of
  either list also shows the placeholder instead of an empty frame, at any level.
  First-party frames are never replaced.
- **The placeholder** is a small self-contained page answered locally (no script, no
  external loads, light and dark): "Krunk blocked content from *host*", **Load** and
  **Always allow on this site** (not offered in private tabs). The buttons navigate the
  frame to its address plus `krunk-embed=<nonce>` (and `&krunk-embed-always=1`). The nonce
  is random, bound to that address, single-use and expires after 10 minutes; it is kept in
  the tab's IO-side state. A request with a valid marker is answered locally (the marker
  never reaches the site) by a page that sends the frame on to the address without the
  marker (`location.replace`, no referrer from the stand-in). A forged, stale or reused
  marker is an ordinary request (the placeholder again).
- **Allowed embeds.** Load allows the frame's site for the tab's page until the tab goes to
  another page; Always also stores (page site → embed site) in Settings `embedAllow`. An
  allowed frame and the requests it makes (initiator in the allowed site) are neither
  replaced nor list-blocked, and send the origin of the page they are on.
- **Settings → Privacy → Tracking protection** lists "Embedded content allowed on sites"
  (one row per site and embed, Remove takes effect at once through `embedAllowRemove`). The
  list stays on the device (it is not synced).

## Bot checks (0.28.0)

Code: `core/src/challenge.rs` (pure, unit-tested), used by `app/src/browser/blocking.rs` and
`bounce.rs`. Captchas and anti-bot services (`CHALLENGE_HOSTS`: Arkose/FunCaptcha incl.
octocaptcha.com, Cloudflare Turnstile, hCaptcha, reCAPTCHA (`google.com/recaptcha/`,
`gstatic.com/recaptcha/`, recaptcha.net), DataDome, HUMAN/PerimeterX, Radware, AWS WAF,
GeeTest) are exempt at **every** level: no filter list blocks a request to them or made by their
frames (EasyPrivacy's `arkoselabs.com/metrics/` rule included), their cookies are not blocked,
their referrer is the engine's, and bounce cleanup never clears them or the big sign-in providers
(`IDP_SITES`). Blocking them protects nothing and makes the site's check fail or loop. Arkose,
DataDome and Radware were taken off `krunk-fingerprinting.txt` for the same reason.

Partitioned (CHIPS) cookies: Krunk's cookie filter makes CEF load and save cookies itself; until
0.28.0 that path dropped partitioned cookies on renderer requests, so a check's "passed" cookie
(DataDome's, Cloudflare's in embedded challenges) never came back and the check looped. The engine
patch `krunk-chips-cookies.patch` gives those requests the frame's partition key, as Chrome's
network service does. Strict's "block all third-party cookies" still blocks partitioned
third-party cookies too (Chrome allows them); unchanged.

## Not done, and why

- **Total Cookie Protection / cookie partitioning.** Chromium can partition third-party
  cookies (CHIPS) only when the site opts in; the engine has no general partitioning switch
  an embedder can turn on. Krunk blocks instead of partitioning.
- **Fingerprint randomisation (farbling).** Brave patches Blink for this; it cannot be done
  from outside the engine without rebuilding Chromium. Krunk blocks fingerprinting *scripts*
  by list instead.
- **Disconnect's lists.** Their licence (CC BY-NC-SA) does not allow redistribution in a
  product. Krunk uses EasyPrivacy, uBO's lists, NoCoin (MIT) and its own fingerprinting list
  (MIT).
- **Query stripping inside pages.** Only top-level navigations are rewritten; links in a page
  keep their parameters until clicked (the same as Firefox), and `fetch()` URLs are left
  alone.
- **Bounce tracking.** Krunk cannot see redirects the engine resolves inside a service worker,
  and a cookie stored by a sub-resource of a bounce page counts only when the page can read it
  (`document.cookie`, not `HttpOnly`).
- **Referrer trimming and the page's own policy.** A page's `referrerpolicy=no-referrer`
  still wins (Krunk only shortens what the engine would send); `unsafe-url` is overridden
  cross-site.
