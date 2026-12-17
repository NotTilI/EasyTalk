<p align="center"><img src="assets/icon.png" width="96" alt="EasyTalk Logo"></p>

# EasyTalk

Chat- und Sprach-App **ohne Server** – nur Peer-to-Peer. Geschrieben in Rust, läuft unter **Windows** und **Linux** als **eine einzige ausführbare Datei**.

## Funktionen

- **Freunde** per Freundescode hinzufügen, Anfragen annehmen/ablehnen, jeden Freund **umbenennen**
  - Beim Hinzufügen gibst du direkt einen Namen ein. Lässt du das Feld leer, wird der Name gespeichert, den die Person selbst gewählt hat (er steht ausgegraut im Feld).
- **Nachrichten** an Freunde und **Gruppen** mit mehreren Personen
- **Sprachanrufe** 1:1 und in Gruppen (Mesh), mit Stummschalten, Ton aus und „spricht gerade“-Anzeige
- **Bildschirm teilen** im Anruf – mit wählbarer Qualität (720p, 1080p, 1440p, Original) und 5/15/30/60 FPS, Vollbildansicht, Mauszeiger wird mit übertragen
- **Bilder und Dateien senden** (bis 8 GB): über die Büroklammer, per Drag & Drop oder **Strg+V** (Bildschirmfoto aus der Zwischenablage). Bilder erscheinen sofort im Chat, andere Dateien nimmt der Empfänger an und wählt den Speicherort
- **Erreichbar/Offline**: Du siehst sofort, wer gerade erreichbar ist
- **Profilbild**: wird angezeigt, solange die Person erreichbar ist – sonst das Standard-Offline-Bild
- **Keine Verläufe**: Nachrichten werden nie auf die Festplatte geschrieben und nur zugestellt, wenn der Empfänger erreichbar ist
- **Ende-zu-Ende-Verschlüsselung** für Nachrichten und Anrufe
- **Ein Konto pro PC**, an den PC gebunden – eine kopierte Kontodatei funktioniert woanders nicht
- **Deutsch und Englisch** (folgt der Systemsprache, umschaltbar in den Einstellungen)
- **Dark-Mode** (Standard) und **Light-Mode** in den Einstellungen
- Alle Grafiken (Icon, Avatare, UI-Icons) und Töne werden von der App selbst erzeugt

## Layout

| Links | Mitte |
| --- | --- |
| Umschalter **Freunde / Chats**, Liste, unten dein Profil und die Einstellungen | Chat-Fenster mit Nachrichten und Eingabe, darüber das Anruf-Fenster |

Die Einstellungen haben zwei Reiter: **Allgemein** (Profil, Freundescode, Design, Sprache, Töne, Audio) und **Erweiterte Einstellungen** (Netzwerk, Status, Konto).

In Gruppen kann zusätzlich rechts die Mitgliederliste eingeblendet werden.

## Download & Start

- **Windows:** `EasyTalk.exe` starten – eine einzelne Datei, keine Installation, keine DLLs.
- **Linux:** `chmod +x EasyTalk && ./EasyTalk` (benötigt ALSA, X11 oder Wayland – auf normalen Desktops vorhanden). Bildschirm teilen braucht eine X11-Sitzung.

**Download:** [Neueste Version](https://github.com/NotTilI/EasyTalk/releases/latest) – `EasyTalk-windows-x64.exe` bzw. `EasyTalk-linux-x64`.

**Updates:** Bei jedem Start schaut EasyTalk, ob es auf GitHub eine neuere Version gibt, und fragt, ob aktualisiert werden soll. Die neue Version wird per SHA-256 geprüft, ersetzt die alte Datei und startet neu. Das ist die einzige Verbindung zu einem Server und lässt sich unter *Erweiterte Einstellungen* abschalten.

## So verbindest du dich mit Freunden

Jeder hat einen **kurzen Code zum Merken**, z. B. `K7F2Q-9XM4T` (steht groß auf dem Startbildschirm und in den Einstellungen).

1. Sag deinem Freund deinen Code – oder schicke ihm über **Einladung kopieren** eine Nachricht.
2. Dein Freund klickt auf **Freund hinzufügen** und tippt den Code ein (Groß-/Kleinschreibung und Bindestrich egal) oder fügt die Einladung ein. Hat er den Code bzw. die Einladung kopiert, erkennt EasyTalk das automatisch und bietet das Hinzufügen an.
3. Du nimmst die Anfrage unter **Freunde → Anfragen** an.

**Wie wird ein kurzer Code ohne Server gefunden?** Der Code ist ein Fingerabdruck (50 Bit) deines öffentlichen Schlüssels. Bei der Suche fragt EasyTalk im lokalen Netzwerk nach und reicht die Frage über die eigenen Freunde weiter (bis zu 3 Stationen). Die gesuchte Person antwortet selbst mit ihrer vollständigen ID und Adresse – nur wenn sie *„Über meinen Code auffindbar sein“* eingeschaltet hat. Die App prüft, dass die ID wirklich zum Code passt; melden sich zwei verschiedene Personen, wird abgelehnt.

**Grenze:** Ohne Server findet die Suche nur Personen, die gerade online sind und entweder im selben Netzwerk sind oder über Freunde erreichbar sind. Kennt ihr noch niemanden gemeinsam, nutzt die **Einladung** – sie enthält zusätzlich den langen Code mit deinen Adressen und funktioniert immer.

### Netzwerk / Erreichbarkeit – ganz ohne Server

EasyTalk nutzt keinen einzigen Server (auch keinen STUN- oder Relay-Server). Freunde finden sich über diese Wege, die automatisch parallel probiert werden:

1. **Gleiches Netzwerk (LAN/WLAN):** automatische Suche per UDP-Broadcast.
2. **Direkt über das Internet:** EasyTalk öffnet den Port per **UPnP** am Router (Standard **47800/TCP**), nutzt **IPv6** und optional eine **feste Adresse** (z. B. DynDNS).
3. **Über gemeinsame Freunde:** Erreichen sich zwei Freunde nicht direkt, leitet ein Dritter, mit dem beide verbunden sind, die Verbindung weiter. Darin läuft eine eigene Ende-zu-Ende-verschlüsselte Noise-Sitzung – der Vermittler sieht nur verschlüsselte Daten. Weitergeleitet wird nur zwischen eigenen Freunden bzw. Gruppenmitgliedern (abschaltbar unter *Erweiterte Einstellungen*).
4. **Hole-Punching:** Über die weitergeleitete Verbindung verabreden beide einen gleichzeitigen direkten Verbindungsaufbau (TCP Simultaneous Open) und wechseln bei Erfolg auf die direkte Verbindung. Die eigene öffentliche Adresse erfährt man dabei von seinen Freunden.

**Grenze:** Ganz ohne Server kann es nicht in *jedem* Netz klappen. Sind zwei Personen beide hinter strikten NATs (z. B. Mobilfunk/CGNAT) ohne UPnP und IPv6 **und** gibt es keinen gemeinsamen, erreichbaren Freund, ist keine Verbindung möglich – dafür bräuchte es einen Server.

## Sicherheit

- Jede Verbindung nutzt das [Noise-Protokoll](https://noiseprotocol.org/) `Noise_XX_25519_ChaChaPoly_BLAKE2s` (Bibliothek `snow`): beidseitige Authentifizierung über X25519-Schlüssel und Verschlüsselung mit ChaCha20-Poly1305.
- Deine ID **ist** dein öffentlicher Schlüssel. Niemand kann sich als dein Freund ausgeben, ohne dessen privaten Schlüssel zu besitzen.
- Audio wird über denselben verschlüsselten Kanal übertragen (16 kHz, G.711 µ-law).
- **Identität schützen:** Der private Schlüssel ist an den PC gebunden verschlüsselt (Windows: DPAPI im Maschinen-Kontext, Linux: Schlüssel aus `/etc/machine-id`). Eine kopierte `identity.json` lässt sich auf einem anderen PC nicht entschlüsseln; EasyTalk legt sie dort beiseite und erstellt ein neues Konto.
- Meldet sich trotzdem jemand mit deinem Schlüssel an, warnt EasyTalk dich.
- Schickt dir jemand eine Anfrage mit demselben Namen wie ein bestehender Freund, warnt EasyTalk vor einem möglichen Nachahmer.
- **Dateien:** Daten fließen erst, nachdem der Empfänger angenommen hat; jede Datei wird per SHA-256 geprüft und erst danach unter ihrem Namen gespeichert (vorher `*.part`). Dateinamen werden bereinigt (keine Pfade, keine versteckten Richtungszeichen (U+202E), mit denen sich z. B. „.exe“ als „.pdf“ tarnen ließe). Bei ausführbaren Dateitypen warnt EasyTalk; empfangene Dateien werden nie automatisch geöffnet.
- **Bilder** (auch Profilbilder und Bildschirmübertragungen) werden nur mit festen Größengrenzen dekodiert – manipulierte „Bild-Bomben“ können den Speicher nicht füllen.
- **Schutz vor Überlastung:** Jede Verbindung hat begrenzte Warteschlangen. Wer Daten nicht abnimmt, wird getrennt; weitergeleitete Verbindungen werden gedrosselt statt unbegrenzt gepuffert. Offene Anfragen und Dateiangebote sind begrenzt.
- Gruppen: Nur **Freunde** können dich zu neuen Gruppen hinzufügen, und nur aktuelle Mitglieder können eine Gruppe ändern.

### Ein Konto pro PC

- Unter Windows liegt das Konto rechnerweit in `%ProgramData%\EasyTalk` – alle Windows-Benutzer des PCs nutzen dasselbe Konto.
- Es läuft immer nur eine Instanz; ein zweiter Start holt das vorhandene Fenster nach vorne.
- Daten früherer Versionen (`%APPDATA%\EasyTalk\data`) werden beim ersten Start übernommen.
- Linux: Ohne Installer/Root-Rechte gibt es keinen rechnerweit beschreibbaren Ordner; dort liegt das Konto in `~/.local/share/easytalk`, und es läuft rechnerweit nur eine Instanz.

Gespeichert werden nur: dein (verschlüsselter) Schlüssel, Name, Profilbild, Freundesliste, Gruppen und Einstellungen.

## Selbst bauen

Voraussetzung: [Rust](https://rustup.rs) (stable).

```powershell
# Windows (erzeugt dist\EasyTalk.exe, statisch gelinkt – keine DLLs nötig)
.\build.ps1
```

```sh
# Linux
sudo apt install pkg-config libasound2-dev
./build.sh
```

Tests: `cargo test` (u. a. echte verschlüsselte Verbindungen, Vermittlung über einen gemeinsamen Freund mit anschließendem Hole-Punching, PC-gebundene Schlüssel).

Assets neu erzeugen: `cargo run --example gen_assets`

### Mehrere Instanzen auf einem Rechner testen (nur Debug-Build)

Die fertige App hat genau ein Konto pro PC. Zum Entwickeln gibt es im **Debug-Build** Testprofile:

```powershell
cargo run -- --profile anna
cargo run -- --profile ben
```

Jedes Profil hat eine eigene Identität; ist der Port belegt, wird automatisch der nächste freie genommen.

## Projektstruktur

```
src/
  main.rs       Start, Threads verbinden
  net.rs        P2P-Netzwerk: Noise-Handshake, Anwählen, LAN-Suche, UPnP, Weiterleitung über Freunde, Hole-Punching
  account.rs    Ein Konto pro PC: Datenordner, Einzelinstanz, Bindung des Schlüssels an den PC
  i18n.rs       Deutsch/Englisch
  proto.rs      Nachrichtenformat zwischen Peers
  core.rs       Logik: Freunde, Anfragen, Gruppen, Chats, Anrufe
  audio.rs      Mikrofon, Mixer, µ-law, synthetische Klingeltöne
  screen.rs     Bildschirmübertragung: Aufnahme (GDI/X11), Verkleinern, JPEG
  update.rs     Updater: neues GitHub-Release finden, laden, prüfen, ersetzen
  identity.rs   Schlüssel, IDs, Freundescodes
  store.rs      Speicherung von Profil/Freunden/Gruppen/Einstellungen
  ui/           egui-Oberfläche (Theme, Icons, Widgets, Hauptfenster)
examples/gen_assets.rs   erzeugt Icon und Standard-Avatare
```

## Bekannte Grenzen

- Kein Echo-Unterdrückung: für Anrufe Kopfhörer verwenden.
- Gruppenanrufe sind ein Mesh – gut für kleine Gruppen (bis ca. 6 Personen). Das gilt auch für Bildschirmübertragungen: jedes Bild geht einzeln an jeden Zuschauer.
- Bildschirmübertragung als JPEG-Einzelbilder: 1080p mit 30 FPS braucht etwa 30–40 Mbit/s. Reicht die Leitung nicht, werden Bilder ausgelassen. Unter Linux nur mit X11, nicht mit Wayland.
- Wechselt eine Verbindung während einer Dateiübertragung (z. B. von „über einen Freund“ zu „direkt“), bricht die Übertragung ab und muss neu gesendet werden.
- Sind beide Seiten hinter strikten NATs ohne UPnP/IPv6 und gibt es keinen gemeinsamen erreichbaren Freund, ist keine Verbindung möglich.
- Wer Zugriff auf den PC hat (alle Windows-Benutzer, Schadsoftware), kann das Konto dieses PCs benutzen – die Bindung schützt nur vor dem Kopieren auf andere Geräte.

## Lizenz

MIT – siehe [LICENSE](LICENSE).
