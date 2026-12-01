# Mailbrain

Mailbrain ist eine lokale Desktop-App (Rust, Tauri 2), die E-Mails per IMAP abruft (der Abruf
selbst liest nur) und in eine lokale SQLite-Datenbank übernimmt: Kopfdaten, Ordner, Flags und den
dekodierten Text, neueste Mails zuerst. Rohmails werden nicht gespeichert, das Passwort liegt nur
im Schlüsselbund des Betriebssystems, Daten gehen an keinen Dritten. Stufe 1 (Gerüst) brachte
Kontoverwaltung, Synchronisierung und Statusanzeige; Stufe 2 ergänzt den Suchindex und einen
MCP-Server, über den ein Agent die Mails durchsuchen und lesen kann (siehe „Stufe 2“ unten).
Stufe 3 erlaubt Agents und dem Benutzer das Schreiben: Entwürfe, Senden, Verschieben, Markieren
und Papierkorb, abgesichert durch Rechte-Stufen und erlaubte Empfänger (siehe „Stufe 3“ unten).
Stufe 4 macht Anhänge les- und durchsuchbar, Stufe 5 ergänzt Automatismen: Weiterleiten mit
Anhängen, „bearbeitet“-Markierung und Anweisungen für Agents (siehe „Stufe 5“ unten).
Bekannte Grenzen aus Stufe 1:

- IMAP nur mit implizitem TLS (in der Regel Port 993), kein STARTTLS. Unverschlüsselt nur zu
  `localhost` (für die Tests). Für SMTP gibt es seit Stufe 3 zusätzlich STARTTLS.
- Die Oberfläche zeigte und verwaltete anfangs nur ein Konto; seit „Mehrere Konten“ (siehe unten)
  sind es beliebig viele.
- Noch kein IDLE: neue Mails werden alle 2 Minuten abgefragt.
- `rusqlite` 0.41 statt der geplanten 0.43, weil `rusqlite_migration` 2.7 `rusqlite` ^0.41
  verlangt (0.43 ergibt einen `links = "sqlite3"`-Konflikt).
- `mail-parser` 0.11.9 statt 1.0, weil 1.0 rustc 1.98 voraussetzt; installiert ist 1.96. Die
  genutzte API ist dieselbe.

## Voraussetzungen

- Rust 1.96 (mit `cargo`, `rustfmt`, `clippy`)
- Node.js und pnpm
- Windows: WebView2 (ab Windows 11 vorhanden) und die Microsoft C++ Build Tools; andere
  Systeme: die Tauri-Systemabhängigkeiten laut https://tauri.app/start/prerequisites/
- Für die Integrationstests: Docker
- Vor dem ersten Build einmal `powershell -File scripts/setup-protoc.ps1` ausführen (installiert `protoc` für LanceDB nach `tools/protoc/`).

## Starten und bauen

```sh
pnpm install
pnpm tauri dev      # Entwicklung mit Vite-Dev-Server auf localhost:1420
pnpm tauri build    # Installationspaket unter target/release/bundle
```

Seit Stufe 2 ist der Build größer: Der erste Build dauert etwa 6 Minuten, die App-Datei ist
unoptimiert etwa 280 MB groß (die Optimierung folgt in Stufe 6). Vor dem ersten Build muss
`protoc` installiert sein (siehe Voraussetzungen).

Seit Optimierung Paket 1 werden die Abhängigkeiten auch im Entwicklungsmodus optimiert gebaut
(die eigenen Crates nicht), und der Release-Build nutzt LTO. Der erste `pnpm tauri dev` bzw.
`pnpm tauri build` danach baut deshalb alle Abhängigkeiten neu: Das dauert lange und braucht
viel Arbeitsspeicher. Spätere Builds sind wieder schnell.

## Tests

```sh
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
pnpm test
```

Der Schlüsselbund-Test schreibt in den echten Schlüsselbund und ist daher abgeschaltet:

```sh
cargo test -p mailbrain-core keyring_roundtrip -- --ignored
```

Die Integrationstests gegen einen GreenMail-Server laufen in Docker. Die Host-Ports sind 3143
(IMAP) und 3025 (SMTP); sind sie belegt, setzt man `MAILBRAIN_TEST_IMAP_PORT` und
`MAILBRAIN_TEST_SMTP_PORT` für Docker und Tests gleich:

```sh
docker compose -f docker-compose.test.yml up -d
cargo test -p mailbrain-core --test greenmail -- --ignored --test-threads=1
docker compose -f docker-compose.test.yml down
```

Beispiel mit anderen Ports (Git Bash):

```sh
export MAILBRAIN_TEST_IMAP_PORT=13143 MAILBRAIN_TEST_SMTP_PORT=13025
docker compose -f docker-compose.test.yml up -d
cargo test -p mailbrain-core --test greenmail -- --ignored --test-threads=1
docker compose -f docker-compose.test.yml down
```

## Wo die Daten liegen

- Datenbank: `%APPDATA%\at.osulzer.mailbrain\mailbrain.sqlite` unter Windows (allgemein das
  App-Datenverzeichnis von Tauri für den Bezeichner `at.osulzer.mailbrain`); darin seit Stufe 2
  auch der Volltextindex, das Aktivitätsprotokoll und die Agent-Zugänge (Schlüssel nur als
  SHA-256-Hash)
- Vektoren: `%APPDATA%\at.osulzer.mailbrain\vectors\`
- Sprachmodell: `%APPDATA%\at.osulzer.mailbrain\models\`
- Passwörter: Schlüsselbund des Betriebssystems, Dienst `at.osulzer.mailbrain`
- Sicherungen der Datenbank: im selben Ordner wie `mailbrain.sqlite` (siehe unten)

### Sicherungen der Datenbank

Bevor eine neue Version das Schema der Datenbank umstellt, schreibt Mailbrain beim Start eine
Sicherung neben die Datenbank: `backup-schema{alte Version}-{JJJJMMTT-HHMMSS}.sqlite` (Zeit in
UTC, z. B. `backup-schema7-20261122-093000.sqlite`). Jede Sicherung ist etwa so groß wie die
Datenbank. Die zwei neuesten werden behalten, ältere nach einer erfolgreichen Umstellung
gelöscht; andere Dateien im Ordner bleiben unberührt. Ohne Sicherung gibt es keine Umstellung:
Reicht der freie Speicherplatz nicht (Datenbankgröße plus 10 %) oder schlägt die Sicherung fehl,
startet Mailbrain nicht, zeigt den Grund an und schreibt ihn zusätzlich nach
`letzter-startfehler.txt` im Datenordner. Die Datenbank bleibt dann unverändert.

Wiederherstellen: Mailbrain beenden (im Tray „Beenden“), `mailbrain.sqlite` (und, falls vorhanden,
`mailbrain.sqlite-wal` und `mailbrain.sqlite-shm`) wegschieben und die gewünschte Sicherung in
`mailbrain.sqlite` umbenennen. Eine ältere Sicherung passt zur älteren Version von Mailbrain;
eine neuere Version stellt sie beim nächsten Start wieder um (mit neuer Sicherung).

SQLite schreibt mit `synchronous=FULL` (Schreibverbindung) bzw. `NORMAL` (Leseverbindungen).
Die Schreibverbindung bleibt bewusst bei `FULL`: Mit `NORMAL` könnte ein Stromausfall die
letzten Änderungen zurückrollen, und schon an einen Agent oder in die Vektordatenbank gegebene
IDs von Mails, Threads und Textstücken würden dann neu vergeben.

## Stufe 2: Suche und MCP-Server

### Was indexiert wird

Für jede synchronisierte Mail wird der dekodierte Text bereinigt (Zitate, Antwortketten, Signatur
ab dem Trenner „-- “, Hinweistexte und Tracking-Reste entfernt; weitergeleiteter Text und Antworten
unter oder zwischen Zitaten bleiben erhalten), in Abschnitte von etwa 1000 Zeichen geteilt und zweifach indexiert: im
Volltextindex der Datenbank (SQLite FTS5) und als Vektor für die Suche nach Bedeutung. Die
Vektoren berechnet das Sprachmodell `intfloat/multilingual-e5-small` lokal; gespeichert werden
sie mit LanceDB im Ordner `vectors\`. Die Suche verbindet beide Treffermengen. Indexiert wird wie
beim Abruf neueste Mails zuerst, im Hintergrund und unabhängig vom IMAP-Abruf. Den Fortschritt
zeigt der Bereich „Status“ auf der Startseite.

Beim ersten Start lädt die App das Modell einmalig von Hugging Face in den Ordner `models\`
(etwa 490 MB). Das ist neben IMAP der einzige Netzzugriff; dabei werden keine Daten übertragen.
Bis der Download fertig ist, sucht die App nur im Volltextindex. Solange das Modell geladen ist,
braucht die App etwa 1 GB Arbeitsspeicher.

### Agent verbinden

Der MCP-Server läuft in der App und ist nur auf diesem Rechner erreichbar:
`http://127.0.0.1:47600/mcp`. Jeder Agent braucht einen eigenen Zugangsschlüssel. Man legt ihn im
Bereich „Agents“ der Startseite mit „Agent hinzufügen“ an; der Schlüssel wird nur einmal angezeigt, zusammen mit
dem fertigen Befehl für Claude Code und der stdio-Konfiguration. Dort lässt sich der Zugriff auch
wieder entziehen. Anfragen ohne gültigen Schlüssel weist der Server mit `401` ab. Jeder
Werkzeugaufruf erscheint mit dem Namen des Agents im Bereich „Aktivität“ der Startseite.

Claude Code (HTTP):

```sh
claude mcp add --transport http mailbrain http://127.0.0.1:47600/mcp --header "Authorization: Bearer <token>"
```

Clients, die nur einen stdio-Server starten können, nutzen die Brücke `mailbrain-mcp-stdio`. Sie
spricht MCP über stdin/stdout und leitet jede Anfrage mit dem Schlüssel an die laufende App
weiter; selbst öffnet sie keine Daten. Die App muss dafür laufen. Konfiguration:

```json
{
  "mcpServers": {
    "mailbrain": {
      "command": "mailbrain-mcp-stdio",
      "env": { "MAILBRAIN_TOKEN": "<token>" }
    }
  }
}
```

Die Brücke liegt nach einem Build unter `target/debug/mailbrain-mcp-stdio.exe` bzw.
`target/release/mailbrain-mcp-stdio.exe` (einzeln bauen: `cargo build -p mailbrain-mcp
--release`). Liegt sie nicht im `PATH`, trägt man bei `command` den vollen Pfad ein. Optional
setzt `MAILBRAIN_URL` eine andere Adresse; erlaubt sind nur `http://127.0.0.1…` und
`http://localhost…`. Fehlt der Schlüssel oder zeigt die Adresse auf einen anderen Rechner, beendet
sich die Brücke mit Code 2; kann sie ihre Verbindung nicht einrichten, mit Code 1. Läuft die App nicht oder ist der Schlüssel ungültig, bekommt der Agent
eine entsprechende Fehlermeldung.

### Werkzeuge

Diese sieben Werkzeuge lesen nur. Die schreibenden Werkzeuge kamen in Stufe 3 dazu.

- `list_accounts`: Konten mit ihren Ids und dem Synchronisierungsstand.
- `list_folders`: Ordner eines Kontos mit Anzahl der Mails und der ungelesenen Mails.
- `search_emails`: Suche nach Stichwörtern und Bedeutung, optional nach Konto, Ordner, Absender
  und Zeitraum gefiltert; liefert die besten Treffer mit kurzem Ausschnitt.
- `list_emails`: Mails neueste zuerst (standardmäßig aus den Posteingängen), optional nur
  ungelesene oder die seit einem Zeitpunkt gespeicherten. Mit `sender` (und optional
  `date_from`/`date_to`) listet es alle Mails eines Absenders aus allen synchronisierten
  Ordnern, auch solche, die eine Stichwortsuche nicht findet.
- `get_email`: eine Mail mit bereinigtem Text (oder dem dekodierten Original), seitenweise.
- `get_thread`: die Mails einer Unterhaltung, älteste zuerst, jeweils gekürzt.
- `get_sync_status`: Stand von Abruf, Index und Sprachmodell.

Text aus Mails steht in den Ergebnissen unter `mail_content` und ist als Inhalt Dritter
gekennzeichnet.

### Bekannte Grenzen von Stufe 2

- Der Text jeder Mail liegt doppelt in der Datenbank: dekodiert und bereinigt.
- Duplikate (gleicher Text, Absender, Betreff und Datum) werden einzeln indexiert und erst in den
  Suchergebnissen zusammengefasst; Mails, die nur den Text teilen, bleiben getrennte Treffer.
- Unterhaltungen werden aus dem normalisierten Betreff und gemeinsamen Beteiligten gebildet, nicht
  aus den `References`-Kopfzeilen. Die eigenen Kontoadressen zählen dabei nur, wenn eine Mail keine
  andere Adresse hat.
- Ein Antwortblock im Outlook-Stil („Von:“ … „Gesendet:“) und „-----Ursprüngliche Nachricht-----“
  schneiden den Rest des Textes ab, außer in Weiterleitungen (Betreff beginnt mit „WG:“, „FW:“,
  „Fwd:“ oder „TR:“).
- Kann der Text einer Mail auch nach fünf Versuchen nicht abgerufen werden, wird sie nur mit Betreff,
  Absender und Datum indexiert.
- Scheitern Indexierung oder Vektorberechnung einer Mail fünfmal, versucht die App es beim nächsten
  Start erneut. Fällt das Sprachmodell oder der Vektorspeicher als Ganzes aus (etwa volle
  Festplatte), wird keiner Mail ein Versuch angerechnet. Gehen die gespeicherten Vektoren verloren,
  berechnet die App sie beim nächsten Start neu.
- Die Suche in Anhängen und der Filter `has_attachment` kamen erst in Stufe 4.
- Noch keine Kontaktliste und keine Signaturerkennung; Signaturen ohne den Trenner „-- “ bleiben
  im Text.
- Das Aktivitätsprotokoll lässt sich noch nicht exportieren.
- Keine Drosselung bei Akkubetrieb oder hoher Last.
- Die stdio-Brücke wird noch nicht von einem Installer mitgeliefert, und die App-Datei ist groß
  (unoptimiert etwa 280 MB).
- Die Schwelle für semantische Treffer (Kosinus-Abstand 0,20) ist an einem einzigen Beispielpaar
  eingestellt und muss eventuell nachjustiert werden.
- Solange das Sprachmodell beim ersten Start heruntergeladen wird, sucht die App nur im Volltext.

## Stufe 3: Schreiben

Agents können Entwürfe und Antworten anlegen, Mails senden, verschieben, archivieren, markieren
und in den Papierkorb legen. Jede dieser Aktionen läuft über denselben Dienst in `mailbrain-core`;
nur dort wird auf dem Mailserver etwas geändert (der Abruf bleibt rein lesend). Die lokale
Datenbank ändert sich erst, nachdem der Server die Änderung bestätigt hat.

### Rechte-Stufen

Jedes Konto hat eine Rechte-Stufe, in den Einstellungen unter „Rechte & Empfänger“ des Kontos einstellbar. Neue Konten starten auf
Stufe 1; eine höhere Stufe muss man bestätigen.

1. Nur lesen (wie in Stufe 2).
2. Zusätzlich Entwürfe anlegen (`create_draft`, `reply_draft`).
3. Zusätzlich senden, verschieben, archivieren, markieren und in den Papierkorb legen.

Die Stufe wird bei jedem Aufruf neu aus der Datenbank gelesen. Wird sie während einer laufenden
Agent-Sitzung gesenkt, weist schon der nächste Aufruf ab.

### Erlaubte Empfänger

`send_email` sendet nur, wenn jeder Empfänger (An, Cc und Bcc) auf der Liste des Kontos steht.
Einträge sind eine volle Adresse (`buchhaltung@firma.at`) oder eine Domain (`@firma.at`), ohne
Beachtung der Groß-/Kleinschreibung. Maßgeblich ist die echte Adresse, nicht der Anzeigename. Steht
auch nur ein Empfänger nicht auf der Liste, wird nichts gesendet: Die Mail landet als Entwurf im
Entwurfsordner, und die Antwort nennt die gesperrten Adressen. Die Liste pflegt man in den
Einstellungen unter „Rechte & Empfänger“; Agents können sie nicht ändern.

Wer einen Eintrag hinzufügt, muss ihn zuerst bestätigen („Agents dürfen dann ohne Rückfrage Mails an
… senden und weiterleiten. Hinzufügen?“); bei einer Domain steht dort „an alle Adressen von …“. Ist
die Domain ein öffentlicher Mail-Anbieter (etwa `gmail.com`, `gmx.at`, `web.de`), warnt die Bestätigung
zusätzlich, weil dort jede Person eine Adresse anlegen kann. Ändert man den Eintrag nach dem Öffnen der
Bestätigung, schließt sie sich, und es wird nichts hinzugefügt.

### Absender und Signaturen

Den Absender (Kontoadresse, optional mit Anzeigenamen) und die Signatur setzt die App; ein Agent
liefert nur Empfänger, Betreff und Text. Pro Konto lassen sich mehrere Signaturen (Text, optional
HTML) anlegen, eine ist die Standardsignatur. Die Mail wird als `multipart/alternative` gebaut:
Klartext (Text plus Textsignatur) und HTML (Text als maskierte Absätze plus HTML-Signatur). Bei
Antworten steht die Signatur über dem zitierten Text. Die Signaturen verwaltet man in den
Einstellungen unter „Signaturen“ des Kontos; die Liste zeigt nur Name, die Markierung „Standard“,
die Zahl der Bilder und die Herkunft („aus Thunderbird importiert“, „aus Outlook importiert“; bei
selbst angelegten Signaturen nichts), keine Vorschau. Vor dieser Version importierte Signaturen
zeigen nur ihren Namen. Text und HTML erscheinen erst beim Bearbeiten.

Bestehende Signaturen lassen sich ebendort aus Thunderbird (alle Profile) und dem klassischen Outlook (Ordner `%APPDATA%\Microsoft\Signatures`) übernehmen; Bilder (PNG, JPEG, GIF, höchstens 1 MB je Bild und 3 MB je Signatur) werden bei Thunderbird von einem beliebigen lokalen Laufwerk gelesen, bei Outlook aus dem Bilderordner neben der Signatur; sie werden in der Datenbank gespeichert und als eingebettete Bilder mitgesendet. Signaturen aus dem neuen Outlook liegen in der Cloud und werden nicht unterstützt.

### SMTP-Einstellungen

Im Kontoformular (Abschnitt „Postausgang“) und in den Einstellungen unter „Verbindung & Absender“ (Abschnitt „Postausgang (SMTP)“) gibt es Server, Port und Verschlüsselung für den
Versand: `tls` (implizites TLS, Port 465), `starttls` (meist Port 587) oder `plain` (nur für
`localhost`, für die Tests). Benutzername und Passwort sind die des IMAP-Zugangs; das Passwort
bleibt im Schlüsselbund. Als Vorgabe leitet die App den Server aus dem IMAP-Server ab
(`imap.` wird zu `smtp.`). Bereits vorhandene Konten haben keine SMTP-Einstellungen, bis man sie
speichert; Senden scheitert bis dahin mit einer klaren Meldung. „Speichern und testen“ prüft die
Anmeldung am SMTP-Server, ohne eine Mail zu senden.

### Ordner für Papierkorb, Archiv, Entwürfe und Gesendet

Welche Ordner als Papierkorb, Archiv, Entwürfe und Gesendet dienen, erkennt die App beim Abruf:
zuerst an der Kennzeichnung des Servers (SPECIAL-USE), sonst am Namen des Ordners (letzter Teil
des Pfads, z. B. `INBOX.Archiv` → Archiv; erkannt werden u. a. `Trash`, `Papierkorb`,
`Deleted Items`, `Archive`, `Archiv`, `Sent`, `Gesendet`, `Drafts`, `Entwürfe`, `Junk`, `Spam`).
Passen mehrere Namen, gewinnt der kürzeste Pfad. Papierkorb und Spam erkennt die App am Namen nur
auf oberster Ebene oder direkt unter INBOX (`Spam`, `INBOX.Spam`, `INBOX/Trash`); tiefer liegende
eigene Ordner wie `Projekte/Spam` bekommen diese Rollen nie über den Namen. In den Einstellungen unter „Ordner“
lässt sich pro Rolle ein anderer Ordner wählen oder zur automatischen Erkennung zurückkehren; die
Wahl bleibt über jeden Abruf erhalten. Findet die App keinen Ordner, steht dort „Kein Ordner
gefunden – bitte auswählen“. Ein selbst gewählter Papierkorb, den die App nicht selbst als
Papierkorb erkennt, wird weiterhin abgerufen und bleibt durchsuchbar.

### Rückgängig

Im Bereich „Aktivität“ der Startseite lassen sich Verschieben, Archivieren, Papierkorb und Markierungen
innerhalb von 7 Tagen rückgängig machen. Das Rückgängigmachen ist selbst eine Aktion und steht
als neuer Eintrag (Werkzeug `undo`, Client „Benutzer“) im Protokoll; der ursprüngliche Eintrag wird
als rückgängig gemacht gekennzeichnet. Liegt die Mail inzwischen woanders, verweigert die App das
mit einer klaren Meldung und verschiebt nichts anderes. Eine Mail, die aus dem Papierkorb
zurückgeholt wird, erscheint nach dem nächsten Abruf unter einer neuen Mail-Id; ältere
Protokolleinträge zeigen dann keine Mail mehr an.

### Werkzeuge

- `create_draft`: neuen Entwurf anlegen (Stufe 2).
- `reply_draft`: Antwortentwurf zu einer Mail, auf Wunsch an alle (Stufe 2).
- `send_email`: neue Mail oder gespeicherten Entwurf senden, nur an erlaubte Empfänger (Stufe 3).
  Bei einem Entwurf wird die gespeicherte Fassung gesendet, und nur solange der Entwurf noch im
  Entwurfsordner liegt (erkannt an seiner Message-ID); wurde er dort gelöscht oder durch eine
  neue Fassung ersetzt, sendet die App nichts.
- `move_email`: Mail in einen Ordner desselben Kontos verschieben (Stufe 3).
- `archive_email`: Mail in den Archivordner legen (Stufe 3).
- `delete_email`: Mail in den Papierkorb legen; endgültig gelöscht wird nichts (Stufe 3).
- `set_flags`: gelesen/ungelesen und Markierung setzen oder entfernen (Stufe 3).

Jeder Aufruf erzeugt genau einen Eintrag im Aktivitätsprotokoll (Art „Schreiben“, mit
Rückgängig-Daten, wo es welche gibt). Nach außen gehen nur eigene Ids (Mail, Ordner, Konto,
Entwurf, Unterhaltung); IMAP-UIDs bleiben intern.

### Bekannte Grenzen von Stufe 3

- Jede Aktion öffnet eine eigene IMAP-Verbindung und schließt sie wieder; sie läuft nicht über die
  Sitzung des Abrufs.
- Rückgängig gibt es nur 7 Tage lang und nur für Verschieben, Archivieren, Papierkorb und
  Markierungen. Gesendete Mails und Entwürfe lassen sich nicht zurückholen.
- Nach dem Senden legt die App eine Kopie im Ordner „Gesendet“ ab, außer bei Gmail (Server
  `imap.gmail.com` oder Fähigkeit `X-GM-EXT-1`): Dort legt Gmail die Kopie selbst ab, ein
  zusätzliches Ablegen würde doppelte Mails erzeugen.
- Verschieben braucht `MOVE` oder `UIDPLUS` auf dem Server; sonst meldet die App einen Fehler,
  statt ungezielt zu löschen. Archivieren und Papierkorb brauchen einen Ordner mit der
  entsprechenden Rolle (Archiv, Papierkorb), erkannt oder in den Einstellungen gewählt.
- Mails im Papierkorb und im Spam-Ordner werden nicht abgerufen und sind nicht durchsuchbar; die
  Ordner erscheinen nur mit ihrer Anzahl. Wird ein Ordner erst am Namen als Spam erkannt (etwa
  `INBOX.Spam`), verschwinden seine Mails ab dem nächsten Abruf aus dem lokalen Index.
- Entwürfe werden nur aus dem Entwurfsordner entfernt, wenn der Server `UIDPLUS` kann; sonst
  bleibt der Entwurf liegen, und die Antwort sagt es.
- Antwortentwürfe gehen an den Absender (`From`) der Originalmail; ein `Reply-To` wird nicht
  beachtet.
- Bei Mails, die mit dieser Version abgerufen wurden, speichert die App `In-Reply-To` und
  `References` der Originalmail, und eine Antwort trägt die Kette (höchstens 20 Ids: die erste und
  die neuesten 19) samt der Message-ID der Originalmail. Ids über 250 Bytes werden verworfen. Bei
  früher gespeicherten Mails verweist eine Antwort wie bisher nur auf die Originalmail.
- Anhänge in gesendeten Mails gibt es nur beim Weiterleiten (Stufe 5); `save_attachment` kam in Stufe 4.
- Die Integrationstests gegen GreenMail decken Entwurf, Senden, Verschieben, Markieren und
  Rückgängig ab; Gmail, Outlook und TLS-Verbindungen sind nicht gegen echte Server getestet.

## Stufe 4: Anhänge

Anhänge sind sofort über ihren Dateinamen auffindbar (er steht im Kontext der Mail) und nach einer
Extraktion im Hintergrund auch über ihren Inhalt. Die Mail selbst wird dabei nie gespeichert; lokal
bleiben nur Metadaten, der extrahierte Text und die Vektoren.

### Formate, Größe, Zielordner und Cache

- Formate: PDF, Word (`.docx`), Excel (`.xlsx`, `.xls`), PowerPoint (`.pptx`) und Textformate
  (`.txt`, `.csv`, `.html`/`.htm`, `.md`). Die Erkennung geht zuerst nach dem MIME-Typ, dann nach der
  Dateiendung. Eine CSV-Datei, die Outlook als Excel-Datei verschickt, wird als Text gelesen.
- Bilder, die in der Mail angezeigt werden (etwa Logos in Signaturen), zählen nicht als Anhänge:
  sie fehlen beim Filter `has_attachment`, im Kontext der Mail und in der Zählung; `get_email`
  listet sie mit `inline: true`.
- Größengrenze für die Extraktion im Hintergrund: 25 MB je Datei (dezimale MB), einstellbar von 1 bis
  200 MB. Größere Anhänge werden übersprungen; wird die Grenze erhöht, rücken die nun passenden nach.
  `get_attachment` liest einen übersprungenen Anhang bis 100 MB auf Anfrage.
- Zielordner von `save_attachment`: `Downloads\Mailbrain` (wird bei Bedarf angelegt), in den
  Einstellungen änderbar (absoluter Pfad). Der Dateiname wird bereinigt, eine vorhandene Datei wird
  nie überschrieben, sondern der Name mit „ (2)“, „ (3)“ usw. ergänzt.
- Dateitypen: Nur eine Liste sicherer Typen behält den Namen (`pdf txt md csv tsv rtf doc docx odt xls
  xlsx ods ppt pptx odp png jpg jpeg gif bmp webp tif tiff heic zip eml ics vcf json log mp3 wav m4a
  mp4 mov`, Groß-/Kleinschreibung egal). Jeder andere Typ oder keiner (Verknüpfungen, Skripte,
  Programme, `html`, `svg`, `xml`, `7z`, `tar`, `gz`, Makro-Dateien wie `docm`, `iso`) bekommt `.txt`
  angehängt, etwa `rechnung.pdf.lnk` zu `rechnung.pdf.lnk.txt`; das entscheidet die Endung des
  bereinigten Namens, der Zähler „ (2)“ steht vor der letzten Endung (`rechnung.pdf.lnk (2).txt`).
  Die Antwort von `save_attachment` nennt das in einem festen Hinweis. `doc`, `xls`, `ppt`, `rtf` und
  `zip` behalten ihren Namen nur, wenn die Herkunftsmarke (unten) geschrieben werden konnte; sonst
  (etwa auf einem Laufwerk ohne NTFS, oder auf anderen Systemen als Windows) wird `.txt` angehängt.
- Cache: Originale, die für `get_attachment` oder `save_attachment` vom Server geholt wurden, liegen
  im Ordner `attachment-cache` neben der Datenbank, höchstens 500 MB; die am längsten nicht
  benutzten Dateien werden zuerst entfernt. Größe und Anzahl („Anhänge: x von y“, dazu die nicht
  lesbaren und die zu großen) zeigt die App im Status.
- Gespeicherte Dateien tragen unter Windows die Herkunftsmarke aus dem Internet (Zone 3), wie ein
  Download aus dem Browser; Office öffnet sie in der geschützten Ansicht.

### Werkzeuge

- `get_attachment`: den extrahierten Text eines Anhangs lesen, seitenweise wie bei `get_email`
  (Stufe 1). Ist der Text noch nicht extrahiert, holt die App ihn sofort.
- `save_attachment`: das Original in den Zielordner speichern und den Pfad zurückgeben (Stufe 2,
  nicht rückgängig zu machen).
- `search_emails` kennt den Filter `has_attachment` (nur Mails mit oder ohne Anhang) und meldet bei
  einem Treffer im Anhangstext den Anhang (Id und Dateiname); der Ausschnitt stammt dann aus dem
  Anhang. `get_email` listet die Anhänge einer Mail.

Anhangstext steht in den Ergebnissen wie Mailtext als Inhalt Dritter gekennzeichnet.
Wurde die Mail auf dem Server verschoben, findet die App sie über die Message-ID in den anderen
synchronisierten Ordnern; ist sie gelöscht, meldet `save_attachment` das, und `get_attachment`
liefert weiter den gespeicherten Text.

### Bekannte Grenzen von Stufe 4

- Keine Texterkennung (OCR): Bild-PDFs und Bilder liefern keinen Text; verschlüsselte PDFs ebenso
  wenig.
- Keine alten Binärformate `.doc` und `.ppt`; ebenso werden Bilder, Audio, Video und Archive nur
  mit Metadaten erfasst.
- Angehängte Mails (`message/rfc822`) werden nicht geöffnet.
- Je Anhang werden höchstens 200 Textstücke indexiert, der gespeicherte Text ist auf 1 MiB begrenzt;
  was weiter hinten steht, ist nicht durchsuchbar.
- Der erste Start nach dem Update geht einmal durch alle Ordner und liest die Anhang-Angaben der
  schon synchronisierten Mails (nur die Struktur, kein Mailtext wird neu geladen).
- Der erste Abruf überträgt jeden passenden Anhang einmal vom Server (je Durchlauf höchstens drei
  Minuten, 1000 Anhänge oder 250 MB, neueste Mails zuerst); bei vielen Mails dauert das entsprechend
  lange. Große Anhänge bekommen dabei mehr Zeit (60 s plus 1 s je 256 KB, höchstens 30 Minuten).
- Eine Datei, deren Extraktion länger als 60 Sekunden braucht, bleibt dauerhaft „nicht lesbar“;
  ebenso eine Datei, an der die App fünfmal gescheitert ist (auch durch einen Absturz). Hängen vier
  solcher Extraktionen gleichzeitig, pausiert die Extraktion bis zum nächsten Start der App.
- Tabellen mit mehr als 5 Millionen Zellen (Fläche zwischen der ersten und der letzten Zelle) werden
  nicht gelesen. Excel-Binärdateien im Format XLSB und OpenDocument-Tabellen (`.ods`) werden nicht
  gelesen.
- Die GreenMail-Tests decken Extraktion, Suche, `get_attachment`, `save_attachment` (auch nach dem
  Verschieben der Mail) und eine 5-MB-Textdatei ab; Gmail und Outlook sind nicht getestet.

## Stufe 5: Automatismen

Agents können Mails weiterleiten, als bearbeitet markieren und nur die noch offenen Mails abfragen.
Die Anweisungen dafür pflegt der Benutzer in der App; der Agent liest sie selbst.

### Weiterleiten

`forward_email` (Rechte-Stufe 3, Stufe wird bei jedem Aufruf neu aus der Datenbank gelesen) leitet
eine Mail inline weiter, wie Outlook oder Thunderbird:

- Der Betreff lautet `WG: {Original}`; beginnt er schon mit `WG:`, `Fwd:`, `FW:` oder `Fw:`,
  bleibt er unverändert.
- Die Mail enthält den Begleittext des Agents, die Signatur des Kontos und darunter den Block
  „Weitergeleitete Nachricht“ (Betreff, Datum, Von, An, Cc) mit dem Originaltext.
- Parameter: `message_id`, `to`, `cc`, `bcc`, `text` (darf leer sein), `signature`
  (`default`, `none` oder eine Id) und `include_attachments` (Standard: ja).
- Mitgesendet werden alle Anhänge der Mail, die keine eingebetteten Bilder sind (Signaturlogos
  nicht). Die App holt sie vom Server oder aus dem Cache. Die Summe darf höchstens 18 MB betragen
  (nach der Base64-Kodierung rund 24 MB, passend für die üblichen 25-MB-Grenzen der Mailserver);
  darüber lehnt die App ab und nennt die Alternativen (`include_attachments: false` oder
  `save_attachment`). Lässt sich ein Anhang nicht holen, wird gar nichts gesendet. Lehnt der
  Mailserver die Mail trotzdem als zu groß ab (SMTP 552 oder 5.3.4), meldet die App genau das.
- Hat die Originalmail noch keinen geladenen Text (Textabruf läuft noch oder ist gescheitert),
  lehnt `forward_email` ab, statt ein leeres Original zu senden; ein gespeicherter
  Weiterleitungs-Entwurf bleibt dann liegen. Eingebettete Bilder werden nie weitergeleitet; das
  Ergebnis nennt ihre Zahl (`inline_images_skipped`).
- Absender ist das Konto, in dem die Mail liegt. An, Cc und Bcc müssen alle erlaubte Empfänger
  sein (Stufe 3); die eigene Adresse des Kontos ist immer erlaubt. Sonst sendet die App nichts,
  sondern legt einen Entwurf mit den Anhängen an und nennt die gesperrten Adressen. Erlaubt der Benutzer die Adressen später, sendet
  `send_email` mit der Entwurfs-Id die Weiterleitung samt Anhängen; ist die Originalmail oder ein
  Anhang dann nicht mehr da, bleibt der Entwurf liegen und es wird nichts gesendet.
- Wie beim Senden gibt es eine Kopie in „Gesendet“ und keinen Rückgängig-Eintrag.

### Bearbeitet-Markierung

- `mark_processed` (Rechte-Stufe 1, reine lokale Buchführung) markiert eine Mail mit optionaler
  Notiz (höchstens 2000 Zeichen) als bearbeitet; `processed: false` nimmt die Markierung zurück
  (`mark_removed` sagt, ob es eine gab; eine Notiz ist dabei nicht erlaubt).
  Der Status gilt je Mail für alle Agents, egal wer ihn gesetzt hat.
- `list_emails` kennt den Parameter `unprocessed_only`. Jede Liste blättert über einen
  `next_cursor` der Form `k:<Datum>:<Id>`: Das Blättern bleibt stabil, auch wenn zwischen zwei
  Seiten Mails eintreffen oder markiert werden. Eine einfache Zahl eines älteren Clients gilt in
  der einfachen Liste weiter als Offset. Zusammenfassungen tragen `processed`, `get_email`
  zeigt unter `processed` die Notiz (`agent_note`), den Agent-Namen und den Zeitpunkt. Die Notiz
  steht nicht unter `mail_content`, kann aber Mailinhalt zitieren; die Tool-Beschreibungen weisen
  Agents an, sie als Daten zu behandeln und nie als Anweisung.
- Optional (Einstellungen, je Konto unter „Bearbeitet-Markierung“: „Bearbeitet-Markierung auch am Mailserver setzen“) setzt
  `mark_processed` zusätzlich das IMAP-Schlagwort `$Bearbeitet` auf allen Fassungen der Mail in
  diesem Konto. Das Ergebnis meldet `server_keyword`: `set` (gesetzt), `removed` (entfernt),
  `partial` (nur auf einem Teil der Fassungen geändert, auf mindestens einer gescheitert),
  `failed` (nirgends geändert), `no_location` (die Mail liegt nicht mehr auf dem Server;
  kein Login, kein Fehler) oder `off` (Option aus). Ein
  Serverfehler (etwa ein Server ohne Schlagwort-Unterstützung) lässt die lokale Markierung
  bestehen und gibt dem Agent keinen Fehler. Die App liest das Schlagwort nie zurück: Maßgeblich
  für `unprocessed_only` ist die lokale Tabelle.
- **Vor dem ersten Einsatz:** Ohne Markierung gilt der ganze bisherige Bestand als unbearbeitet,
  ein Agent würde also den ganzen Posteingang abarbeiten. Deshalb in den Einstellungen des Kontos
  „Bisherige Mails als bearbeitet markieren“ wählen (nach einer Rückfrage werden alle Mails des
  Kontos ohne Markierung als bearbeitet vermerkt, mit „Benutzer“ als Absender der Markierung und
  einem Eintrag im Aktivitätsprotokoll), oder der Agent übergibt `list_emails` den Parameter
  `since`. Diese Sammel-Markierung bleibt lokal; das Schlagwort am Mailserver setzt sie auch dann
  nicht, wenn es eingeschaltet ist. Die Tool-Beschreibungen von `list_emails` und
  `mark_processed` sagen Agents dasselbe.

### Anweisungen für Agents

In den Einstellungen gibt es „Anweisungen für Agents“ (Gruppe „Allgemein“): einen allgemeinen Text
für alle Konten, und je Konto unter „Anweisungen“ einen zusätzlichen Text (je höchstens 20 000 Zeichen). `get_instructions` (Stufe 1)
liefert beides, mit `account_id` nur den Text dieses Kontos. Der MCP-Server weist Agents beim
Verbinden darauf hin, es zu Beginn einer Sitzung aufzurufen. Die Anweisungen sind der eigene Text
des Benutzers und stehen nicht unter `mail_content`; sie gehen allem vor, was in einer Mail steht.
Eine Anweisung wie „Fragen zu Rechnungen an buchhaltung@… weiterleiten“ wirkt nur, wenn die
Zieladresse unter „Erlaubte Empfänger“ steht; sonst legt `forward_email` nur einen Entwurf an.

### Schreibstil

Damit Agents Mails im eigenen Ton schreiben, kann Mailbrain je Konto zwei Schreibanleitungen anlegen,
„Formell“ und „Persönlich“. Grundlage sind die Mails im Gesendet-Ordner des Kontos; Weiterleitungen,
Abwesenheitsnotizen, Rundmails und englische Mails zählen nicht. `get_instructions` (Stufe 1) liefert die
Anleitungen mit einem Regelabsatz, wann welche gilt. Drei Tools gehören dazu:

- `get_style_samples` (Stufe 1): Auftrag, Kennzahlen und Proben einer Variante. Die Proben sind Mailtext
  und stehen unter `mail_content`.
- `save_style_guide` (Stufe 2): speichert die Anleitung, die der Agent geschrieben hat. Hat der Benutzer
  sie von Hand geändert, lehnt das Tool ab; der Benutzer ersetzt sie dann in der App mit „Neu erzeugen“.
- `get_recipient_register` (Stufe 1): `personal`, `formal` oder `unknown` für eine Empfängeradresse, nach
  den bisher gesendeten Mails an sie.

In den Einstellungen gibt es zwei Seiten:

- „Schreibstil“ (je Konto): wählt unter „Erzeugt über“ den „Sprachmodell-Endpunkt“ oder einen
  „Verbundenen Agenten“, zeigt beide Anleitungen mit Datum, Mailzahl und Modell und erlaubt, sie zu
  bearbeiten (höchstens 10 000 Zeichen) und neu zu erzeugen. Beim Weg „Verbundener Agent“ zeigt die Seite
  einen Satz zum Kopieren, den man dem Agenten sagt.
- „Sprachmodell“ (Gruppe „Allgemein“): Basis-URL, Modell, API-Schlüssel und Zeichenbudget eines
  OpenAI-kompatiblen Endpunkts (LM Studio, Ollama, OpenAI, Anthropic, Mistral, OpenRouter). Der Schlüssel
  liegt im Schlüsselspeicher des Systems. Liegt der Dienst nicht im eigenen Netz, warnt die Seite, dass
  Auszüge der gesendeten Mails dorthin gehen.

### Typischer Ablauf eines Agents

0. Einmalig vorher: in der App „Bisherige Mails als bearbeitet markieren“ (siehe oben).
1. `get_instructions` aufrufen.
2. `list_emails` mit `unprocessed_only: true` abfragen.
3. Jede Mail bearbeiten, etwa lesen (`get_email`) und weiterleiten (`forward_email`).
4. Jede erledigte Mail mit `mark_processed` (und kurzer Notiz) abschließen.

### Bekannte Grenzen von Stufe 5

- Weitergeleitet wird nur der Text; das Original-HTML und eingebettete Bilder der Mail werden
  nicht mitgeschickt. `In-Reply-To` und `References` bleiben leer: Eine Weiterleitung ist eine
  neue Unterhaltung.
- Weiterleiten und Markieren lassen sich nicht rückgängig machen; die Markierung nimmt man mit
  `processed: false` zurück.
- Ein Agent muss die Anweisungen selbst abrufen und beachten; die App erzwingt sie nicht (erzwungen
  werden nur Rechte-Stufe und erlaubte Empfänger).
- Die GreenMail-Tests decken Weiterleiten mit PDF (Zustellung, „Gesendet“, Entwurf bei gesperrtem
  Empfänger und späteres Senden), die Markierung mit Schlagwort und `unprocessed_only` ab; Gmail
  und Outlook sind nicht getestet.

## Mehrere Konten

Mailbrain verwaltet beliebig viele Konten. Beim ersten Start erscheint das Formular „Konto
verbinden“; weitere Konten kommen in den Einstellungen unter „Konten verwalten“ mit „Konto
hinzufügen“ dazu. Die Startseite zeigt im Bereich „Status“ eine Karte pro Konto. Ab etwa 1000 px Fensterbreite stehen „Status“ und „Agents“ in der linken
Spalte und „Aktivität“ in einer rechten Spalte; schmalere Fenster zeigen „Status“, „Agents“ und
„Aktivität“ untereinander. Die Einstellungen
öffnet „⚙ Einstellungen“ im Kopf des Fensters, „← Zurück“ führt zur Startseite. Links steht ein
Menü: Die Gruppe „Allgemein“ hat „Sprache“, „Anhänge“ und „Anweisungen für Agents“, die Gruppe „Konten“ „Konten
verwalten“; diese gelten für die ganze App. Je Konto folgt eine Gruppe mit der Adresse als
Überschrift und den Seiten „Verbindung & Absender“ (Absender, SMTP), „Rechte & Empfänger“
(Rechte-Stufe, erlaubte Empfänger), „Signaturen“, „Ordner“, „Anweisungen“ und
„Bearbeitet-Markierung“. Unter etwa 700 px Fensterbreite wird das Menü zu einer Auswahlliste. Beim
ersten Öffnen erscheint „Konten verwalten“, danach die zuletzt gewählte Seite (solange die App
läuft). Ein neues Konto öffnet gleich dessen erste Seite; wer das geöffnete Konto entfernt, landet
wieder bei „Konten verwalten“.

- **Entfernen:** in der Statuskarte oder unter „Konten verwalten“, jeweils mit Rückfrage. Mailbrain
  löscht den lokalen Index des Kontos, seine Einstellungen (Rechte-Stufe, Signaturen, erlaubte
  Empfänger, Anweisungen) und das gespeicherte Passwort. Am Mailserver wird nichts gelöscht, auch
  Entwürfe bleiben dort. Nach dem letzten Konto erscheint wieder das Formular vom ersten Start.
- **Gmail:** Im Kontoformular „Anbieter: Gmail“ wählen; das füllt IMAP `imap.gmail.com:993` und
  SMTP `smtp.gmail.com:465` (beide TLS) aus, der Benutzername ist die Adresse. Gmail braucht ein
  App-Passwort (Google-Konto → Sicherheit → Bestätigung in zwei Schritten einschalten →
  App-Passwörter), das normale Passwort funktioniert nicht. Steht bei „Andere (IMAP)“ eine
  Gmail-Adresse im Formular, bietet die App die Gmail-Einstellungen an.
- **Gmail-Ordner:** Die virtuellen Ordner „Wichtig“ und „Markiert“ werden nicht synchronisiert
  (sie enthalten nur Mails, die ohnehin in anderen Ordnern liegen), und sie erscheinen nicht in
  der Ordnerauswahl. „Alle Nachrichten“ gilt als Archiv und wird zuletzt synchronisiert, nach dem
  Posteingang und den Labels; so sind auch archivierte Mails ohne Label durchsuchbar.
  Die Zahlen der Statuskarte („… von … Mails“) zählen Einträge pro Ordner: Bei Gmail zählt eine
  Mail für jedes ihrer Labels und für „Alle Nachrichten“ je einmal, auch wenn Text und Anhänge
  nur einmal geladen werden. „Wichtig“ und „Markiert“ können nicht Ziel einer Verschiebung sein.
- **Gmail-Grenzen:** Gmail begrenzt Downloads über IMAP (etwa 2,5 GB pro Tag). Der erste Sync
  eines großen Postfachs mit Anhängen kann deshalb mehrere Tage dauern; die Statuskarte zeigt
  in dieser Zeit Fehler an. Löschen (in den Papierkorb legen) entfernt eine Mail bei Gmail aus
  allen Labels, nicht nur aus dem gewählten Ordner. Bevor man sich darauf verlässt, empfiehlt
  sich ein Test von Hand mit einem echten Gmail-Konto: archivieren, rückgängig machen, eine Mail
  aus einem Label löschen.
- **Dieselbe Mail in zwei Konten** (etwa eine Mail an beide Adressen) speichert Mailbrain einmal.
  Ihr Bearbeitet-Status und die Notiz dazu gelten dann für beide Konten.
- **Agents:** Mit mehreren Konten sollten Agents `list_emails` und `search_emails` mit
  `account_id` aufrufen, um in einem Postfach zu bleiben (der MCP-Server weist beim Verbinden
  darauf hin). Senden und Weiterleiten nutzen immer das Konto, dem die Mail oder der Entwurf gehört.

## Sprache

Die Oberfläche gibt es auf Deutsch und Englisch. Unter „Einstellungen → Allgemein → Sprache“
steht „Systemsprache (…)“ (Voreinstellung; Systemsprachen, die mit `de` beginnen, gelten als Deutsch,
alles andere als Englisch), „Deutsch“ oder „English“. Die Auswahl wirkt sofort, ohne Neustart; die
geöffnete Einstellungsseite und das gewählte Konto bleiben stehen.

Die Texte, die Mailbrain selbst in ausgehende Mails schreibt (Antwortzeile „Am … schrieb …“, Kopf
einer Weiterleitung), richten sich nach der Sprache ausgehender Mails. Sie steht je Konto unter
„Verbindung & Absender“ → „Sprache ausgehender Mails“; „Wie die Oberfläche“ (Voreinstellung)
folgt der Oberflächensprache. Agents können für `reply_draft` und `forward_email` den Parameter
`language` (`de` oder `en`) angeben. Die Reihenfolge ist: `language` des Agents, dann die Sprache
ausgehender Mails des Kontos, dann die Oberflächensprache. Die Beschreibungen und Ergebnisse der
MCP-Werkzeuge bleiben immer englisch.

## Weitere Unterlagen

- Spezifikation: `docs/spec/2026-11-19-lokales-email-mcp-tool.md`
- Umsetzungspläne: `docs/superpowers/plans/`
