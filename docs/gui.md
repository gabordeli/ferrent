# Ferrent GUI

A `ferrent-gui` iced-alapú thin client: TLS-en csatlakozik a daemonhoz, és a
torrent listát szerveroldali lapozással jeleníti meg.

## Szerverprofil és pinning

- A profilok a `~/.config/ferrent/gui.toml` (vagy `$XDG_CONFIG_HOME`) alatt
  vannak, `0600` móddal; az API token ebben a fájlban van.
- Első csatlakozáskor a daemon certificate SHA-256 fingerprintjét mutatja.
  „Trust and connect” után eltárolja; későbbi egyezésnél azonnal csatlakozik,
  eltérésnél a várt és a bemutatott fingerprintet is kiírja.
- A kapcsolat TLS, a CA PEM a trust anchor; a token nem kerül logba.

## Tábla

- A sorok virtualizáltak: csak a viewport körüli ~20 sor rajzolódik.
- A lista szerveroldali `ListTorrents` kérésekkel jön, `limit = 100`
  lapokban; a viewport elhagyásakor a következő lap töltődik.
- A fejléc kattintható: `ID`, `NAME`, `PROGRESS`, `DOWN`, `UP` szerint
  rendez (még egyszer kattintva csökkenő). A `STATE` oszlop nem
  szerveroldalon rendezhető.
- A szűrő mező a névre szűr szerveroldalon, 150 ms debounce-szal.
- Egyszeres kattintás kijelöl; Ctrl+kattintás hozzáad/elvesz;
  Shift+kattintás tartományt jelöl ki. A kijelölés oldalak között is megmarad.
- Jobb kattintás a soron kontextusmenüt nyit (Pause/Resume, Remove).
- A jobb oldali Details panel az egy kiválasztott torrent adatait, több
  kiválasztott esetén a kiválasztottak listáját mutatja.

## `.torrent` hozzáadása

A toolbaron a `.torrent` helyi útvonala és a **daemon hostján** értelmezett
save path adható meg. A GUI a fájl nyers bájtjait küldi (`AddTorrent.metainfo`),
így távoli daemonnal is működik. Egy `.torrent` fájl az ablakra húzva is
hozzáadható; a save path ilyenkor a mező aktuális értéke.

A fájlkezelőből (dupla kattintás, „Megnyitás ezzel”) indított
`ferrent-gui %F` **nem nyit második ablakot**: a futó példány egy per-user
Unix socketen (`$XDG_RUNTIME_DIR/ferrent-gui.sock`) át megkapja az útvonalat,
előhozza a saját ablakát, és az Add modal előtöltve jelenik meg. A
másodikként indult folyamat az átadás után kilép. A `--measure` mérés saját
példányt indít. Ha a socket nem hozható létre, a GUI ugyanúgy elindul, csak
a single-instance viselkedés marad el.

## Műveletek

- Pause, Resume és Remove: a kijelölt sorokra azonnal, optimista módon
  frissül a tábla; a daemon hibája esetén a korábbi sorállapot visszaáll.
- Remove után a lap újratöltődik; pause/resume után a következő poll hozza
  a szerver igazságát.

## Import (másik kliensből)

A bal oldali sáv **Importálás** pontja egy önálló, teljes szélességű oldalt
nyit; a forrás jelenleg a Deluge (a daemon hostján lévő `state/` könyvtár, pl.
`/var/lib/deluged/config/state`). A plugin-config könyvtár üresen hagyva a
`state/` mellett keresendő. A forrásillesztő (`ferrent_import::Source`) miatt
a következő kliensek (Transmission, uTorrent, qBittorrent) új adapterként
kerülnek be, a felület és az RPC változatlan marad.

1. **Előnézet** — csak olvas. A találatok táblában jelennek meg: név, méret,
   címke, **mentési út** és tracker-host, illetve hogy a daemonban már megvan-e.
   A mentési utat és a resume blobot a Deluge `state/torrents.fastresume`
   fájljából olvassa, ezért az import a valódi mappába kerül, és a meglévő
   adatot nem kell újraellenőrizni.
2. **Szűrés** — név-regex, tracker-regex, mentési út (a valós értékek
   legördülője), címke, és „Csak ami még nincs meg”. A szűrők a teljes
   jelöltlistán futnak, laptól függetlenül; a tábla 100 soros ablakokban
   lapoz.
3. **Kijelölés** — soronkénti pipa, vagy **Összes találat kijelölése**
   (a szűrőnek megfelelő összeset), illetve **Kijelölés törlése**.
4. **Importálás szüneteltetve** — csak a kijelölt info-hash-eket adja hozzá,
   a hiányzó címkéket létrehozza, a torrenteket **paused** állapotban tartja;
   a meglévőket kihagyja. Az eredmény torrentenként: hozzáadva / kihagyva /
   hiba, a forrás figyelmeztetései alatta.
A bejövő port mező alatt **„Véletlen bejövő port minden indításkor"**
jelölő is van: ilyenkor a port mező 0, a daemon induláskor kér egy szabad
portot az OS-től (libtorrent `:0`), és a státuszsáv a **tényleges** portot
mutatja. A router forwardot ilyenkor minden indítás után a látható portra
kell állítani — a `ferrent-cli net` `random:` sora és a status badge segít.
A jelölő és a fix port kölcsönösen kizárja egymást (a GUI és a daemon is
ellenőrzi).

A **Beállítások → Kapcsolat** fül a bejövő port alatt a **port mapping**
sorát is mutatja: `UPnP/NAT-PMP` megnyitotta-e a portot (és melyik külső
porton), a legutóbbi mapping-hiba szövegét, vagy hogy a router még nem
válaszolt. A `ferrent-cli net` ugyanezt `mapping:` sorként írja ki; a GUI a
hibát pirossal, a sikeres mappinget zölddel jelzi.

A státuszsávban **frissítés-jelzés** jelenik meg: a GUI a weboldal
`version.json`-ját legfeljebb 6 óránként egyszer olvassa (a
`~/.cache/ferrent/update.json` a gyorsítótár), és ha a közzétett verzió
nagyobb a futóénál, a gomb a **jelenlegi és az elérhető** verziót mutatja.
Kattintásra **telepít**, platformonként:

- **AppImage**: letölti a képet, ellenőrzi a `version.json`-ban közzétett
  SHA-256-ot, majd egy rename-nel lecseréli a futó fájlt (`$APPIMAGE`) —
  hiba esetén a régi marad;
- **.deb**: `pkexec apt-get install --only-upgrade ferrent ferrent-gui`
  (polkit kér jelszót), utána újra kell indítani a GUI-t;
- **egyéb** (pl. Windows/NSIS előnézet): a letöltési oldalt nyitja meg.

Sikertelen ellenőrzés vagy letöltés nem érinti a daemont (a GUI kérdez, a
daemon nem). A `FERRENT_UPDATE_URL` környezeti változó a teszteléshez
más `version.json`-ra állítja a forrást.

5. **Címkék importálása** — a forrás `label.conf`-jában deklarált **összes**
   címkét létrehozza a színével együtt, torrent hozzáadása nélkül (az import
   előtt is futtatható). Az előnézet után a forráskártya azt is kiírja,
   hány címke van a forrásban.

A daemon a `debian-deluged` tulajdonú `/var/lib/deluged/config` alól olvas;
`600`-as `label.conf` esetén a `ferrent` usernek ACL kell
(`setfacl -R -m u:ferrent:rX`, illetve `-d` a default ACL-hez, mert a
`deluged` cserével írja a fájlokat). A részletek: `docs/cli.md`.

A művelet ismételhető (idempotens), és ugyanazt a kódot használja, mint a
`ferrent-cli import-deluge`; a részletek: `docs/deluge-migration.md`.

![Import oldal](images/import-page.png)

![A tábla az import után](images/import-paused-table.png)

## Felhasználók és szerepek (Beállítások → Felhasználók)

A `token_file` tokenje mindig `admin`; a fül a `[[auth.user]]` bejegyzéseket
listázza (név, szerep, van-e token / jelszó) és kezeli:

- **Név** beírása (vagy egy sorra kattintás) kiválasztja a célt.
- **Hozzáadás**: létrehozza a felhasználót a kiválasztott szereppel; a tokent
  **egyszer** kiírja (a config csak a SHA-256-ot tárolja).
- **Jelszó beállítása**: argon2 hash-t ír, ez a webes belépéshez kell.
- **Szerep beállítása**: `viewer` (olvas) / `operator` (torrentek) /
  `admin` (config és felhasználók).
- **Új token**: a régi token azonnal érvényét veszti.
- **Törlés** (piros): a felhasználó és a tokenje megszűnik.

Alatta a **Legutóbbi műveletek**: a naplózott módosítások (ki, mit, mikor),
a daemon audit-gyűrűjéből (500 bejegyzés). A státuszsor bal oldalán a
`mint <név> (<szerep>)` a token mögötti felet mutatja; a `viewer` írásra
`PermissionDenied`-t kap (a GUI hibaüzenetben kiírja).

![Felhasználók fül](images/settings-users.png)

## Billentyűparancsok

| Billentyű | Művelet |
|---|---|
| `Space` | kijelölt torrentek pause/resume |
| `Delete` | kijelölt torrentek remove |
| `Ctrl+F` | szűrő mező fókusz |
| `Ctrl+R` | aktuális lap frissítése |
| `Ctrl+A` | az aktuális lap összes sorának kijelölése |
| `Ctrl+O` | `.torrent` útvonal mező fókusz |
| `↑` / `↓` | kijelölés mozgatása |
| `PageUp` / `PageDown` | kb. egy viewport mozgatása |
| `Home` / `End` | első / utolsó sor |
| `Esc` | kijelölés és kontextusmenü törlése |

A text input fókusza alatt a billentyűk a mezőbe mennek; kattints a táblára
a visszaváltáshoz.

## Mérés

A `--measure` flag (a `--connect`-tel) 5 másodpercig automatikusan görget,
majd `fps`, `rss_kb`, `rows` és `visible_rows` sorokat ír és kilép. A
`crates/gui/examples/demo_server.rs` 4 000 mock torrentes daemont indít a
méréshez:

```bash
cargo run --release -p ferrent-gui --example demo_server -- \
    --torrents 4000 --port 50129 --data-dir /tmp/ferrent-demo-data
XDG_CONFIG_HOME=/tmp/ferrent-demo-home \
    cargo run --release -p ferrent-gui -- --connect --measure
```

A részletes mérés: `docs/measurements/m2-gui-table.md`.

## Web parity (M13-T10)

A böngészős kliens ugyanazt az adatot mutatja, mint a desktop GUI: a
`ferrent-web` REST + SSE gateway a daemon RPC-it fordítja, a részletek panel
pedig a peer-eket, a trackereket (hozzáadás/törlés) és a web seed listát is
kezeli, a fejléc ⚙ gombja a daemon configját szerkeszti revízióellenőrzéssel.

![Ugyanaz a lista desktopon (balra) és a weben (jobbra), sötét
témában](images/parity-dark.png)

![Ugyanaz a lista világos témában: desktop (balra) és web
(jobbra)](images/parity-light.png)

A web Settings oldal a daemon config TOML-ját szerkeszti (revízió és a
környezeti felülírások jelölésével):

![Web Settings: a daemon config TOML-ja](images/web-settings.png)

A billentyűparancsok
(`Space`, `Delete`, `Ctrl+F/R/A/O`, nyilak, `Home`/`End`, `Esc`, `?`)
a desktop listáját követik, a `?` súgó-overlay a weben is megvan.
