# Funkciók

A Ferrent három futtatható egységből áll: `ferrentd` (daemon, a torrent
motor és az állapot), `ferrent-gui` (natív desktop kliens) és `ferrent-web`
(REST + SSE gateway a böngészős UI-hoz). A CLI (`ferrent-cli`) a daemon
gRPC API-ját vezérli. A részletes Deluge-összevetés:
[docs/feature-matrix.md](feature-matrix.md).

## Daemon (`ferrentd`)

- **Motor:** libtorrent 2.0 (statikusan linkelve a `.deb`-ben), 4 000
  torrentes mérési céllal; a mock `MockEngine` libtorrent nélkül is fut.
- **Állapot:** redb store + fastresume; leállításkor a resume adatok a
  store-ba mennek, induláskor recheck nélkül állnak vissza. A store
  könyvtárazárat tart, ezért egy adatkönyvtáron egy daemon fut.
- **E-mail:** `[notify.smtp]` — a kész/hiba esemény a megadott postaládába
  megy (starttls/implicit/none), a meglévő outbox retryval és dead-letterrel;
  a `SendTestNotification` is küld. A jelszó AES-256-GCM-mel titkosítva áll a
  configban és az outboxban (`enc:…`), a kulcs a config mellett
  (`secret.key`, 0600); a GUI Settings → Notifications blokkban szerkeszthető.
  A levél kártyája a logót **beágyazott képként** viszi (CID); néhány ingyenes
  szolgáltató ezt spamnak minősíti — a saját domain relayje átengedi.
- **Kézbesítési mód csatornánként:** `immediate` vagy `digest` 5/15/30/60
  perces összesítővel (`mode` + `digest_every_secs` a Telegram- és az SMTP-
  szabályon); a digest az outboxot csoportosítja, üres ablakban nem küld,
  és a **hiba mindig azonnal** megy.
- **Értesítő tartalom:** az üzenet az esemény helyi idejét (`HH:MM`), a torrent
  nevét, hibánál a motor hibaüzenetét, befejezésnél a mentési útvonalat viszi
  (hosszú útvonal középen rövidül); a webhook JSON ugyanezt adja (`error`,
  `torrent.save_path`), a digest sorai időbélyeggel jelennek meg.
- **Streaming:** `GET /api/torrents/{id}/stream/{file}` a gateway-n, `Range`
  (206 + `Content-Range`); a daemon 256 KiB-os darabokban adja a fájlt, nem
  tölti memóriába. Sequential mellett watch-while-downloading.
- **Kicsomagolás:** `[extract]` — a befejezett zip/tar.gz archívumot a
  célmappába bontja (opcionális törléssel); traversal- és link-védelem,
  ütközésnél kihagy, hibánál csak eseményt naplóz.
- **Hozzáadás:** `.torrent`, magnet URI és kliens-metainfo is; a magnet
  info-dictje a swarmtól jön, a store addig a URI-t tartja, majd a valódi
  blobot menti (restart a magnet nélkül, recheck nélkül áll vissza).
- **API:** TLS gRPC, önaláírt cert + fingerprint pinning, Bearer token;
  56 RPC (torrentek, fájlok, trackerek, web seedek, címkék, limitek,
  config, import, státusz, watch stream).
- **Konfiguráció:** TOML (`/etc/ferrent/config.toml`), revíziózott
  `GetConfig`/`SetConfig`; a környezeti változók felülírják
  (`FERRENT_*`), a felülírt kulcsok `env_locked`-ként látszanak.
- **Queue:** szerveroldali sorrend, aktív letöltés/seed limitekkel;
  a `queue` szakasz kapcsolható.
- **DiskGuard:** zónák (library) + staging mappák, szabadhely-kapu; a
  letöltés a stagingbe megy, befejezéskor a zónába mozog. A címke saját
  mozgatási célja (Deluge-import) is library-ként oldja fel a kezdő lemezt,
  zóna nélkül is; a hiányzó staging mappa létrejön.
- **Ütemező:** sávos (green/yellow/red) időzóna-kezeléssel, a sávok
  sebesség- és pause-szabályai a configban.
- **RSS-figyelő:** feed poll, dedup, automatikus add; feed-enként rendezett
  címszabályok (`[[rss.feed.rule]]`: regex + címke, az első találat nyer,
  a többi elem kimarad), a `links_are_torrents` kapcsoló a nem `.torrent`
  végű letöltő linkekhez (pl. ncore `rss_dl.php`). A szabály címkéje a
  torrent hozzáadásakor azonnal a daemon címke-hozzárendelésébe kerül (ez
  vezérli a listát, a számlálókat és a befejezéskori mozgatást), és egy
  később beállított szabály a korábban címke nélkül felvett feed-elemeket is
  pótolja (befejezett torrentet a címke mappájába mozgatva). A GUI
  szabály-modalt és előnézetet ad, amely torrentenként megmutatja a nyertes
  szabályt; a CLI `rss --preview` a feedet kérdezi le (`PreviewRssFeed`).
- **AutoAdd:** figyelt mappák, méret/mtime stabilitás, free-space gate,
  label/move műveletek; a scanner állapota lekérdezhető. A hozzáadás
  globálisan (`[session] add_paused`) vagy mappánként szüneteltetve megy,
  info-hash szerint dedupálva.
- **Esemény-trace:** tartós redb-ring (a legújabb 5000 bejegyzés)
  állapotváltásokról, mozgatásokról, relocate-okról, recheckekről és
  hook-eseményekről; `ListEvents` RPC, `ferrent-cli events`, GUI Activity.
- **Hookok:** esemény (hozzáadva/befejezve/hiba) → parancs, timeout,
  napló (`GetHookStatus`).
- **Értesítés:** webhook/Telegram outbox, újrapróbálkozás, dead-letter.
- **IP-blokklista:** eMule/PeerGuardian és CIDR források, path vagy
  http(s) URL, periodikus frissítés.
- **qBittorrent Web API emuláció:** a `*arr` kliensek által használt
  végpontok ([docs/compat-arr.md](compat-arr.md), a Ferrent REST-je:
  [docs/web-api.md](web-api.md)).
- **Telemetria:** Sentry/Bugsink kliens, a várt hibák (leállt daemon,
  rossz token) nem generálnak issue-t ([docs/security.md](security.md)).

## Desktop GUI (`ferrent-gui`)

- Virtualizált torrent-tábla 4 000 sorral, szerveroldali szűrés,
  rendezés és lapozás; oldalsáv a státusz-számlálókkal és címkékkel.
- Sor-menü: pause/resume/remove, recheck, fájlprioritás, címke, tracker-
  és web seed szerkesztés, áthelyezés, átnevezés.
- Details fülek: Általános, Fájlok, Peer-ek, Trackerek, Statisztika,
  Aktivitás (a daemon tartós esemény-trace-e a kiválasztott torrentre).
- Szerverprofilok fingerprint pinninggel, `gui.toml` (0600).
- Importálás oldal: Deluge forrás előnézettel, szüneteltetett hozzáadás.
- Sötét/világos téma, magyar és angol UI.

## CLI (`ferrent-cli`)

Minden daemon RPC-hez parancs, `--json` minden olvasó parancson, egységes
exit kódok, lokalizált súgó. Teljes referencia példákkal:
[docs/cli.md](cli.md).

## Web (`ferrent-web`)

- REST + SSE gateway a daemon gRPC-ja fölé, token-izolációval; a SPA a
  `webui/` alatt, a gateway szolgálja ki.
- **Web Push:** saját VAPID kulcs + subscription store; torrent kész/hiba
  eseményre böngésző-értesítés (`[push]`, 912a657). A SPA PWA-ként
  telepíthető (manifest + service worker; iOS 16.4+ home-screen PWA).
- Telepítés: [docs/web-install.md](web-install.md); API:
  [docs/web-api.md](web-api.md).

## Import és migráció

- Deluge `state/` + plugin-configok importja (címkék, autoadd, execute,
  scheduler), szüneteltetett hozzáadással, info-hash deduppal:
  [docs/deluge-migration.md](deluge-migration.md). A daemon a `GetStatus`-ban
  jelzi, tesztelt-e a platform (Windows: még nem — a GUI elrejti az oldalt, a
  CLI `import-deluge` továbbra is elérhető).
- uTorrent `resume.dat` + `.torrent` import (`ferrent-cli import-utorrent`),
  `--save-root`/`--path-map` útvonal-képezéssel, szüneteltetve:
  [docs/utorrent-migration.md](utorrent-migration.md).

## Nemzetköziesítés

- A GUI, a CLI és a súgók egy közös katalógusból (`ferrent-i18n`) jönnek;
  alapértelmezés a magyar, `FERRENT_LANG=en` angolra vált. A `--json`
  kulcsok nyelvfüggetlenek.

## Még hiányzik (2026-11-25)

A részletes, kód-mért lista a [feature-mátrix 5. szakaszában](feature-matrix.md#5-a-tényleges-hiányosságok-fontosság-szerint);
a viselkedési korlátok a [limitations.md](limitations.md)-ben.

**Deluge-paritás:**

- **Streaming** – HTTP stream letöltés közben (a sequential flag már van).
- **Extractor** – automatikus kicsomagolás befejezés után.
- **Torrent-név átnevezése** – a fájlnév-átnevezés kész, a torrent neve nem.
- **Darabtérkép** – a nézet kész (GUI *Darabok* fül, web canvas, `ferrent-cli pieces`,
  `#90`); a darabszintű **prioritás** (első/utolsó darab jelölő) még nincs,
  ezért a web options panel jelölője nem perzisztál.
- **SMTP e-mail értesítés** – webhook/Telegram/Web Push van, e-mail nincs
  (v1-ben nem cél).
- **Prevent-suspend** – desktop-only, alacsony prioritás.
- **Többoldalas kereső** – qBittorrent-szintű kényelem.

**Kliens-rés:**

- A **web UI** 2026-11-30 óta tud Importot (előnézet + szüneteltetett
  hozzáadás, Deluge és uTorrent forrással), torrentenkénti queue-move-ot, és
  a recheck/reannounce/limits/relocate már a daemon RPC-jére megy. A torrent
  options panelből a nem támogatott jelölők (első/utolsó darab, auto-managed,
  ratio) kikerültek; a connection/slot limitek perzisztálnak.
- A **GUI** torrent-név átnevezést nem tud, a darabtérkép viszont kész
  (2026-11-30); a queue-move megvan (gomb + RPC + CLI).

**Platform:**

- **Windows:** előnézet (ZIP + NSIS, cross-build); a futásidejű igazolás
  (service, config-út, token-ACL, GUI) hátra van.
- **macOS:** nincs build. **iOS:** parkol, nincs build
  ([platform-support.md](platform-support.md)).
