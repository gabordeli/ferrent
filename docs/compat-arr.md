# Ferrent a *arr stack mögött

A Sonarr / Radarr / Lidarr (a „\*arr" stack) nem tölt le semmit: indexert
kérdez, a találatot pedig egy **letöltési kliensnek** adja át, majd a kész
fájlt a saját könyvtárába mozgatja. A Ferrent ebben a szerepben használható:
a `[compat.qbittorrent]` szekció a qBittorrent Web API 2.9.3 egy szeletét
utánozza, amit a Sonarr/Radarr/Prowlarr a „qBittorrent" klienssel beszél.

A daemon maga marad a letöltési motor; a kompatibilitási végpont külön,
csak olvasni/vezérelni tudja a már futó torrenteket. Ha nincs *arr stacked,
a `[compat.qbittorrent]` szekció `enabled = false` maradhat.

## Config

```toml
[compat.qbittorrent]
enabled = true
# A *arr ezt a címet hívja; loopbacken tartsd, a login sima jelszó.
listen = "127.0.0.1:8090"
username = "admin"
password = "valtoztasd-meg"

# Kategória → mentési út. A *arr a kategóriát küldi minden addnál.
[compat.qbittorrent.category_paths]
tv = "/mnt/usbhdd1/media/tv"
movies = "/mnt/usbhdd1/media/movies"
```

A mentés után a daemon a `config.toml`-t újraolvassa; a kompat végpont a
következő kéréstől az új beállítással fut (a `listen` címhez daemon-restart
kell).

## Kategória = címke

A *arr „category" fogalma a Ferrentben **címke**. Az add a kategóriát
címkeként hozza létre (ha még nincs) és a torrenthez rendeli, így:

- a torrent a listában és a szűrőkben a kategóriája alatt látszik;
- ha a címkének van `move_completed_path`-ja (DiskGuard / label editor), a
  befejezett torrent oda mozog — ez a *arr importjának a forrásmappája;
- a `category_paths` a kezdő (staging) utat adja, ha a kérés nem küld
  `savepath`-et.

A *arr oldalán a kategóriát a letöltési kliens beállításában kell megadni;
a Ferrent a `torrents/info` válaszban ugyanezt adja vissza `category`
néven, amiből a *arr eldönti, hogy az import rá tartozik-e.

## Sonarr / Radarr beállítás

Settings → Download Clients → **+** → qBittorrent:

| Mező | Érték |
|---|---|
| Host | `127.0.0.1` (vagy a daemon hostja) |
| Port | a `listen` portja, pl. `8090` |
| Username / Password | a config `username` / `password` |
| Category | `tv` (Sonarr) / `movies` (Radarr) |
| Use this client for new downloads | be |

Ellenőrzés kézzel:

```bash
curl -s -c /tmp/fr.jar -d 'username=admin&password=valtoztasd-meg' \
  http://127.0.0.1:8090/api/v2/auth/login          # Ok.
curl -s -b /tmp/fr.jar http://127.0.0.1:8090/api/v2/torrents/info | head
```

A `torrents/info` `hash` mezője a torrent **infohash**-e (a Ferrent id nem
kerül ki), így a *arr a saját nyilvántartásához tudja kötni.

## Amit a shim tud

| Végpont | Mit ad |
|---|---|
| `POST /api/v2/auth/login` | `Ok.` + `SID` cookie (HttpOnly) |
| `GET /api/v2/app/version`, `webapiVersion` | `v4.6.5`, `2.9.3` |
| `GET /api/v2/torrents/categories` | a `category_paths` kulcsai |
| `GET /api/v2/torrents/info` | hash, name, state, progress, size, sebesség, ratio, eta, category, save_path |
| `POST /api/v2/torrents/add` | `.torrent` (multipart) **vagy** `urls=magnet:…`; `category`, `savepath`, `paused` |
| `POST /api/v2/torrents/pause` / `resume` / `delete` | a `hashes` listára |

## Korlátok

- **Nem qBittorrent.** Nincs `torrents/queue`, `torrents/trackers`,
  `sync/maindata`, RSS és seed-limit végpont; a qB kliens app és a qB webes
  felülete nem fog működni rajta. A Sonarr/Radarr által használt rész
  viszont megvan.
- **Magnet:** a shim elfogadja (`urls=magnet:…`), a metainfo a swarmtól jön.
  Az add azonnal létrejön, de a fájllista és a pontos méret a metadata
  megérkezése után lesz teljes; a daemon a metainfot utólag menti a
  store-ba, restart után magnet nélkül áll vissza.
- **Állapotnevek:** a Ferrent állapotait képezi le qB nevekre; a `*arr` a
  `error` állapotot hibaként jelzi, a `paused`-ot „paused"-ként kezeli.
- **Hitelesítés:** egyetlen felhasználónév/jelszó a configból, sima
  összehasonlítással; a munkamenet HttpOnly cookie. Csak loopbackre vagy
  megbízható LAN-ra nyisd, vagy tedd reverse proxy mögé.

Kapcsolódó: [web-api.md](web-api.md) (a Ferrent saját REST-je),
[limitations.md](limitations.md), [features.md](features.md).
