# SJNmusic Home Assistant Integration

Diese Integration bindet den [SJNmusic](https://github.com/Serverjonas/SJNMusic)-Daemon als **Media Player** in Home Assistant ein.

## Was sie tut

- Erzeugt eine `media_player.sjnmusic`-Entität.
- Zeigt den aktuell spielenden Titel, Interpret, Album, Fortschritt und Dauer an.
- Steuert Wiedergabe (Play/Pause/Stop/Next/Previous) und Lautstärke über die HTTP-API von `sjnmusicd`.
- Funktioniert mit der HA-App auf Android/iOS, inklusive **Lockscreen-Controls** und **Quick Settings**, weil sie nativ das `media_player`-Konzept von HA nutzt.

## Was sie nicht tut

- Kein Browse Media / keine Musikbibliothek in HA.
- Keine Quellen-Auswahl (Sources).
- Kein Streaming von HA aus heraus; die Wiedergabe läuft immer auf dem `sjnmusicd`-Host.

## Voraussetzungen

- Ein laufender `sjnmusicd`-Daemon (siehe [SJNmusic README](../README.md)).
- Home Assistant (Core, Supervised oder OS).
- Optional: ein Bearer-Token, wenn `sjnmusicd` mit Authentifizierung läuft.

## Installation

### 1. Dateien ablegen

Kopiere den Ordner `custom_components/sjnmusic` aus diesem `ha-integration`-Verzeichnis in dein HA-Config-Verzeichnis:

```bash
# Beispiel auf HA OS / supervised
cp -r ha-integration/custom_components/sjnmusic /config/custom_components/sjnmusic
```

Die Dateistruktur sollte dann so aussehen:

```
config/
└── custom_components/
    └── sjnmusic/
        ├── __init__.py
        ├── api.py
        ├── config_flow.py
        ├── const.py
        ├── manifest.json
        ├── media_player.py
        ├── strings.json
        └── translations/
            ├── de.json
            └── en.json
```

### 2. Home Assistant neu starten

Nach dem Ablegen der Dateien muss Home Assistant neu starten, damit die Integration erkannt wird.

### 3. Integration hinzufügen

1. Gehe in HA zu **Einstellungen → Geräte & Dienste → Integrationen**.
2. Klicke auf **+ (Integration hinzufügen)** und suche nach **SJNmusic**.
3. Gib ein:
   - **Host**: die IP oder der Hostname des Rechners, auf dem `sjnmusicd` läuft (z. B. `192.168.1.42` oder `localhost`).
   - **Port**: der Port, auf dem `sjnmusicd` lauscht (Standard: `8080`).
   - **Bearer Token** (optional): falls du `sjnmusicd` mit `--auth-token` gestartet hast, gib das Token hier ein.
4. Bestätige mit **Senden**.

Es erscheint die Entität `media_player.sjnmusic`.

## Nutzung

- In der HA-Entity-Karte kannst du Play/Pause, Vor/Zurück und die Lautstärke steuern.
- Die HA-App auf Android/iOS erkennt den Media Player automatisch und bietet **Lockscreen-Buttons** sowie das **Schnellzugriffs-Menü** an.
- Der Titel, die verstrichene Zeit und die Gesamtdauer werden alle 5 Sekunden aktualisiert.

## API-Endpunkte (von sjnmusicd)

Die Integration nutzt folgende Endpunkte deines `sjnmusicd`:

| HA-Aktion | Endpunkt |
|-----------|----------|
| Status / Titel | `GET /now-playing` |
| Lautstärke lesen | `GET /volume` |
| Play / Resume | `POST /resume` |
| Pause | `POST /pause` |
| Stop | `POST /stop` |
| Nächster Titel | `POST /skip` |
| Vorheriger Titel | `POST /previous` |
| Lautstärke setzen | `POST /volume` |

## Entwicklung / Anpassung

Der Code lebt unter `custom_components/sjnmusic/`:

- `manifest.json` – Integration-Metadaten.
- `const.py` – Konstanten (Domain, Default-Port).
- `api.py` – Wrapper um die HTTP-API von `sjnmusicd`.
- `__init__.py` – Setup / Unload der Config Entry.
- `config_flow.py` – Einrichtungs-Assistent (Host, Port, Token).
- `media_player.py` – Die `MediaPlayerEntity`.

## Lizenz

MIT (wie das SJNmusic-Projekt).
