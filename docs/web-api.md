# Ferrent web API (v0.5)

A `ferrent-web` gateway REST felülete a daemon gRPC-ját tükrözi. Minden
`/api/*` végpont session cookie-t kér (kivéve a login), a böngésző sosem látja
a daemon tokent. TLS-t a reverse proxy ad; a gateway loopbacken figyel.

## Hitelesítés

| Metódus | Útvonal | Törzs | Válasz |
|---|---|---|---|
| POST | `/api/login` | `{"username": "…", "password": "…"}` | `200 {"name","role","read_only","ttl"}` + `Set-Cookie: ferrent_session=…; HttpOnly; SameSite=Strict` |
| POST | `/api/logout` | – | `200` + kiléptető cookie |
| GET | `/api/session` | – | `200 {"name","role","read_only","daemon","sessions"}` |
| GET | `/health` | – | `200/503 {"status":"ok"\|"degraded","daemon":bool,"read_only":bool}` |

- A **neves bejelentkezés** a daemonban fut (`Authenticate` RPC): a gateway
  csak továbbadja a jelszót, és a daemon által kiadott session tokennel hívja
  tovább a daemon RPC-ket. Így a naplózott felhasználó a daemonban is az,
  aki cselekszik.
- Üres `username` (vagy ismeretlen user a régi, egyszerű beállításnál) a
  gateway saját `web.password`-jére esik vissza, `admin` szerepkörrel — a
  korábbi egyjelszavas telepítés változatlanul működik.
- **5 login kísérlet / perc / kliens** (`X-Forwarded-For` első értéke, különben
  a közvetlen cím); a hatodik `429`.
- A session memóriában él, a gateway restartja kijelentkeztet. A cookie
  élettartama a daemon session TTL-je (`ttl`), nem a gateway beállítása.
- `read_only = true` mellett minden mutáció `403`. **`viewer` szerepkörnél
  ugyanez**: olvas, de nem ír; az `admin` kell a config és a felhasználók
  kezeléséhez (a daemon `PermissionDenied`-je 403-ként jön vissza).

## Torrentek

| Metódus | Útvonal | Leírás |
|---|---|---|
| GET | `/api/torrents` | lapozott lista; query: `filter`, `state`, `label`, `sort`, `desc`, `offset`, `limit` (max 1000, alap 100) |
| GET | `/api/torrents/{id}` | egy torrent |
| GET | `/api/torrents/{id}/files` | `{"files":[{"path","size","progress","priority"}]}` |
| POST | `/api/torrents/{id}/move` | `{"direction":"up"\|"down"}` — torrentenkénti queue-move (`MoveTorrent`) |
| POST | `/api/torrents/{id}/recheck` | `{"id","rechecked":true}` (`RecheckTorrent`) |
| POST | `/api/torrents/{id}/reannounce` | `{"id","reannounced":true}` (`ForceAnnounce`) |
| PUT | `/api/torrents/{id}/limits` | `{"max_download_speed","max_upload_speed"}` KiB/s-ban (Deluge-egység), `{"max_connections","max_upload_slots"}`; 0 = örököl |
| POST | `/api/torrents/{id}/relocate` | `{"path":"/mnt/…"}` → `{"id","destination","moving"}` (`RelocateTorrent`, recheck-kel) |
| GET | `/api/release` | `{"version","download"}` — a weboldal `version.json`-jából, a gatewayen át (a nginx a fájlt közvetlenül szolgálja ki, CORS nélkül) |
| POST | `/api/import/preview` | `{"source","state_dir","config_dir","options"}` → `{"torrents","labels","warnings","present"}` (`ImportPreview`) |
| POST | `/api/import/state` | `{"source","state_dir","config_dir","info_hashes","labels_only","paused"}` → `{"outcomes","added","skipped","failed","warnings","labels_created"}` (`ImportState`; az UI mindig `paused:true`) |
| GET | `/api/torrents/{id}/pieces` | `{"num_pieces","piece_size","have","columns","rows","grid"}` — a `grid` 100×24, cellánként 0–4 (a darabtartomány negyedei); a gateway aggregál, hogy a böngésző ne kapjon darabonkénti bitet |
| GET | `/api/torrents/{id}/peers` | `{"peers":[{"endpoint","client","progress","download_rate","upload_rate"}]}` |
| GET | `/api/torrents/{id}/trackers` | `{"id","trackers":[{"url","status","seeds","leechers","message","next_announce","fails"}]}` |
| POST | `/api/torrents/{id}/trackers` | `{"url":"udp://…"}` → a frissített tracker lista |
| DELETE | `/api/torrents/{id}/trackers?url=…` | a frissített tracker lista |
| GET | `/api/torrents/{id}/webseeds` | `{"id","web_seeds":["https://…"]}` |
| PUT | `/api/torrents/{id}/webseeds` | `{"urls":["https://…"]}` — a **teljes** lista cseréje |
| POST | `/api/torrents/{id}/sequential` | `{"on":true}` → `{"id","sequential"}` |
| POST | `/api/torrents/{id}/super-seeding` | `{"on":true}` → `{"id","super_seeding"}` |
| POST | `/api/torrents/{id}/rename-file` | `{"index":0,"name":"new.mkv"}` → `{"id","files":[…]}` |
| POST | `/api/torrents/{id}/rename` | `{"name":"Új név"}` → `{"id","name"}`; csak a lista neve változik, a lemez nem |
| POST | `/api/torrents/{id}/piece-boost` | `{"first":true,"last":false}` → `{"id","first_piece","last_piece"}` |
| GET | `/api/torrents/{id}/stream/{index}` | `Range: bytes=0-1023` → `206` + `Content-Range`; range nélkül `200` |
| POST | `/api/torrents` | hozzáadás; `201 {"id"}`; duplicate → `409 {"id","duplicate":true}` |
| POST | `/api/torrents/{id}/pause` | `200 {"id","paused":true}` |
| POST | `/api/torrents/{id}/resume` | `200 {"id","paused":false}` |
| DELETE | `/api/torrents/{id}?delete_files=true` | `200 {"id","removed":true}` |
| PUT | `/api/torrents/{id}/label` | `{"label":"movies"}` (üres = levétel) → `{"id","label"}` |
| POST | `/api/torrents/bulk` | `{"action":"pause"\|"resume"\|"remove","ids":[…]}` → `{"ok":[…],"failed":[{"id","error"}]}` |

**Add törzs:** `magnet` (string) **vagy** `metainfo` (base64 `.torrent`);
opcionális `name`, `save_path`, `label`, `total_bytes`, `paused`. Ha a
`save_path` üres és van `label`, a daemon a címke zónájának stagingjére tölt.

**Lista válasz:** `{"torrents":[…],"total":n,"limit":n}`. A `total` a szűrés
utáni összes elem, lapozás előtt.

**Torrent objektum:** `id, name, total_bytes, state, progress, download_rate,
upload_rate, seeds, peers, eta_seconds, save_path, label, error,
queue_position, infohash, pause_reasons, sequential, super_seeding`.

**`state` szűrő:** `queued, checking, downloading, seeding, paused, error,
moving` (üres/`all` = mind). **`sort`:** `id, name, progress, download_rate,
upload_rate, queue, label`.

## Push (Web Push)

A gateway a saját VAPID kulcspárjával küld; a böngésző a `PushManager`-rel
iratkozik fel, a subscription a gateway store-jában marad. Minden végpont
session-cookie-t kér.

| Metódus | Útvonal | Leírás |
|---|---|---|
| GET | `/api/push/config` | `{"enabled":true,"public_key":"<base64url P-256>","subscriptions":n}` |
| POST | `/api/push/subscribe` | a `PushSubscription.toJSON()` teste: `{"endpoint","keys":{"p256dh","auth"}}` → `{"count":n}`; ugyanaz az endpoint frissül, nem duplikálódik |
| DELETE | `/api/push/subscribe` | `{"endpoint":"…"}` → `{"unsubscribed":bool}` |
| GET | `/api/push/subscriptions` | `{"subscriptions":[{"id","host","added","last_seen","user_agent"}]}` |
| DELETE | `/api/push/subscriptions/{id}` | `{"unsubscribed":bool}` |
| POST | `/api/push/test` | `{"endpoint":"…"}` → `{"queued":true}`; egy tesztértesítés |

A payloadot a service worker fordítja szövegre: `{"kind":"finished","name":…}`,
`{"kind":"error","name":…,"message":…}`, `{"kind":"test"}` — a `tag` a
torrentenkénti coalescing. `410 Gone`/`404` esetén a gateway törli a
subscriptiont. Ha a push ki van kapcsolva, a `config` `enabled:false`, a többi
végpont **404** `{"error":"push is disabled"}`.

## Egyéb

| Metódus | Útvonal | Leírás |
|---|---|---|
| GET | `/api/status` | `{"torrents","download_rate","upload_rate","free_space_bytes","import_enabled","states":{…},"scheduler":{…}}` |
| GET | `/api/labels` | `{"labels":[{"name","color","move_completed_path","download_rate_limit","upload_rate_limit","torrent_count"}]}` |
| POST | `/api/labels` | `{"name":"movies","color":"#2f81f7"}` → `201 {"name"}` |
| DELETE | `/api/labels/{name}` | `{"name","removed","cleared"}` |
| GET | `/api/events` | SSE: `event: deltas`, `data: {"changed":[…],"removed":[…]}` |
| GET | `/api/config` | `{"revision":n,"env_locked":["bind"],"toml":"…"}` — a daemon config dokumentuma |
| PUT | `/api/config` | `{"toml":"…","revision":n}` → `{"revision":n+1}`; elavult revízió → **412** |

Az SSE a daemon `Watch` streamjét **coalescálva** adja: legfeljebb egy üzenet
a coalesce ablakban (alap 1 s), csak a változott torrentekkel, 15 s
keep-alive-pal. Reconnect után a kliens a read API-ból szinkronizál.

## Hibák

Minden hiba `{"error":"…"}` törzsű.

| HTTP | Mikor |
|---|---|
| 400 | érvénytelen query/törzs (pl. ismeretlen `state`, rossz base64) |
| 401 | nincs vagy lejárt session |
| 403 | read-only gateway mutáción |
| 404 | ismeretlen torrent id |
| 409 | duplicate add (a meglévő id-vel) |
| 412 | daemon oldali üzleti feltétel (pl. disk guard kapu) |
| 429 | login limit |
| 502/503 | daemon hiba / nincs kapcsolat |

A gRPC kódok leképezése: `NotFound→404`, `InvalidArgument/OutOfRange→400`,
`AlreadyExists→409`, `FailedPrecondition→412`, `PermissionDenied→403`,
`Unavailable→503`, `DeadlineExceeded→504`, egyéb → `502`.

## Korlátok

- Bulk: max **1000** id, részleges eredménnyel.
- A `metainfo` base64, a magnet URI változatlanul megy a daemonnak; a
  metainfo a swarmtól jön, a store utólag menti (restart magnet nélkül).
- Nincs CORS: a SPA azonos originon él (a reverse proxy szolgálja ki).
- A qBittorrent-emuláció **külön** végponton fut, nem a gateway alatt:
  [docs/compat-arr.md](compat-arr.md).
