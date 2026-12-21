# SJNmusic Home Assistant Integration

Diese Integration bindet den [SJNmusic](https://github.com/Serverjonas/SJNMusic)-Daemon als vollständiges Media-Player-System in Home Assistant ein.

## Was sie bietet

| Bereich | Entitäten / Services | Was du damit tun kannst |
|---------|---------------------|------------------------|
| Wiedergabe | `media_player.sjnmusic` | Play/Pause, Skip, Lautstärke, Titel/Künstler/Album-Anzeige, Fortschrittsbalken |
| Smart-Modus | `switch.sjnmusic_smart_mode`, `sensor.sjnmusic_smart_mode` | Adaptive Wiedergabe an/aus (Switch zeigt Status), Status anzeigen |
| Queue | `button.sjnmusic_queue_clear`, `button.sjnmusic_queue_shuffle`, `sensor.sjnmusic_queue_length` | Queue leeren, mischen, Länge anzeigen |
| Playlists | `select.sjnmusic_playlist`, `service sjnmusic.play` | Playliste auswählen und abspielen |
| Bibliothek | `select.sjnmusic_song` | Einzelnen Titel aus der Bibliothek auswählen und zur Queue hinzufügen |
| Anzeige | `sensor.sjnmusic_playing` | Zeigt den aktuell laufenden Titel und die Queue |
| Repeat | `select.sjnmusic_repeat_mode` | Repeat-Modus umschalten (off/one/all) |
| Bibliothek | `service sjnmusic.play`, `service sjnmusic.init`, `service sjnmusic.import` | Titel spielen, neu laden, Dateien importieren |
| Steuerung | `button.sjnmusic_play_pause`, `button.sjnmusic_rewind`, `button.sjnmusic_skip`, `button.sjnmusic_stop`, `button.sjnmusic_play_all` | Ein-Klick-Aktionen (Rewind springt 10 Sekunden zurück) |
| Diagnose | `sensor.sjnmusic_now_playing`, `sensor.sjnmusic_volume_level`, `sensor.sjnmusic_repeat_mode` | Aktueller Titel, Lautstärke, Repeat-Modus |

Auf Android/iOS zeigt die HA-App automatisch **Lockscreen-Controls** und das **Quick Settings-Menü**, weil die Integration nativ HA's `media_player` nutzt.

## Voraussetzungen

- Ein laufender `sjnmusicd`-Daemon (siehe [SJNmusic README](../README.md)).
- Home Assistant Core, Supervised oder OS.
- Optional: ein Bearer-Token, wenn `sjnmusicd` mit `--auth-token` läuft.

## Installation

### 1. Dateien ablegen

Kopiere den Ordner `custom_components/sjnmusic` in dein HA-Config-Verzeichnis:

```bash
cp -r ha-integration/custom_components/sjnmusic /config/custom_components/sjnmusic
```

Dateistruktur:

```
config/
└── custom_components/
    └── sjnmusic/
        ├── __init__.py
        ├── api.py
        ├── button.py
        ├── config_flow.py
        ├── const.py
        ├── manifest.json
        ├── media_player.py
        ├── select.py
        ├── sensor.py
        ├── strings.json
        └── translations/
            ├── de.json
            └── en.json
```

### 2. Home Assistant neu starten

Nach dem Ablegen der Dateien muss Home Assistant neu starten.

### 3. Integration hinzufügen

1. Gehe zu **Einstellungen → Geräte & Dienste → Integrationen**.
2. Klicke auf **+ (Integration hinzufügen)** und suche nach **SJNmusic**.
3. Gib ein:
   - **Host**: IP oder Hostname des `sjnmusicd`-Rechners (z. B. `192.168.1.42` oder `localhost`).
   - **Port**: Port von `sjnmusicd` (Standard: `8080`).
   - **Bearer Token** (optional): falls `sjnmusicd` mit Auth läuft.
4. Bestätige mit **Senden**.

Es werden automatisch alle Entitäten erstellt:
- `media_player.sjnmusic`
- `sensor.sjnmusic_now_playing`
- `sensor.sjnmusic_playing`
- `sensor.sjnmusic_smart_mode`
- `sensor.sjnmusic_queue_length`
- `sensor.sjnmusic_repeat_mode`
- `sensor.sjnmusic_volume_level`
- `button.sjnmusic_play_pause`
- `button.sjnmusic_rewind`
- `button.sjnmusic_skip`
- `button.sjnmusic_stop`
- `button.sjnmusic_play_all`
- `button.sjnmusic_queue_clear`
- `button.sjnmusic_queue_shuffle`
- `switch.sjnmusic_smart_mode`
- `select.sjnmusic_repeat_mode`
- `select.sjnmusic_playlist`
- `select.sjnmusic_song`

### 4. Entitäten ausblenden (optional)

Du siehst nicht alle 16 Entitäten auf einmal. In der HA-Entitäten-Liste kannst du diejenigen ausblenden, die du nicht als eigene Karte brauchst. Der `media_player` ist die Hauptsteuerung; Buttons und Selects sind bequeme Zusatz-Shortcuts.

## Nutzung als Lovelace-Karte (Beispiel)

Eine kompakte Karte mit Media Player und den wichtigsten Shortcuts:

```yaml
type: vertical-stack
cards:
  - type: "custom:mini-media-player"
    entity: media_player.sjnmusic
  - type: grid
    columns: 3
    square: false
    cards:
      - type: button
        entity: button.sjnmusic_play_pause
        name: Play/Pause
      - type: button
        entity: button.sjnmusic_queue_clear
        name: Queue leeren
      - type: switch
        entity: switch.sjnmusic_smart_mode
        name: Smart
      - type: button
        entity: button.sjnmusic_queue_clear
        name: Queue leeren
      - type: select
        entity: select.sjnmusic_playlist
        name: Playliste
      - type: select
        entity: select.sjnmusic_repeat_mode
        name: Repeat
```

## Dienste (Services)

Die Integration registriert Dienste unter der Domain `sjnmusic`, die du in Automationen oder Skripten nutzen kannst:

| Dienst | Parameter | Beschreibung |
|--------|-----------|--------------|
| `sjnmusic.play` | `query` (string) | Titel suchen und spielen |
| `sjnmusic.init` | `song` (string), `url` (string, optional) | Titel laden und spielen |
| `sjnmusic.add` | `query` (string) | Titel zur Queue hinzufügen |
| `sjnmusic.import` | `paths` (liste von strings) | Lokale Dateien in die Bibliothek importieren |
| `sjnmusic.smart_start` | – | Adaptive Smart-Wiedergabe starten |
| `sjnmusic.smart_stop` | – | Smart-Modus beenden |
| `sjnmusic.queue_clear` | – | Queue leeren |
| `sjnmusic.queue_shuffle` | – | Queue mischen |

Beispiel-Automation (YAML):

```yaml
action:
  - service: sjnmusic.play
    data:
      query: "mein lieblingssong"
target: {}
```

## API-Endpunkte (von sjnmusicd)

Die Integration nutzt folgende Endpunkte deines `sjnmusicd`:

| Funktion | Endpunkt |
|----------|----------|
| Status / Titel | `GET /now-playing` |
| Lautstärke lesen | `GET /volume` |
| Queue | `GET /queue` |
| Smart-Status | `GET /smart` |
| Repeat | `GET /repeat` |
| Playlists | `GET /playlists` |
| Play / Resume | `POST /resume` |
| Pause | `POST /pause` |
| Skip | `POST /skip` |
| Spulen (Rewind) | `POST /seek` |
| Play All | `POST /play/all` |
| Lautstärke setzen | `POST /volume` |
| Repeat setzen | `POST /repeat` |
| Queue leeren | `POST /queue/clear` |
| Queue mischen | `POST /queue/shuffle` |
| Smart starten | `POST /smart` |
| Smart stoppen | `POST /smart/stop` |
| Playliste spielen | `POST /playlists/{name}/play` |
| Bibliothek suchen | `GET /search?q=...` |
| Dateien importieren | `POST /import` |
| Titel laden | `POST /init` |

## Entwicklung / Anpassung

- `manifest.json` – Integration-Metadaten.
- `const.py` – Konstanten (Domain, Default-Port, Service-Namen).
- `api.py` – Wrapper um die HTTP-API von `sjnmusicd`.
- `__init__.py` – Setup / Unload, Service-Registrierung.
- `config_flow.py` – Einrichtungs-Assistent.
- `media_player.py` – Die `MediaPlayerEntity`.
- `sensor.py` – Sensoren (Now Playing, Playing, Smart, Queue, Volume, Repeat).
- `button.py` – Ein-Klick-Buttons (Play/Pause, Skip, Stop, Smart, Queue, etc.).
- `select.py` – Auswahlfelder (Repeat-Modus, Playlists, Titel-Picker).

## Lizenz

MIT (wie das SJNmusic-Projekt).
