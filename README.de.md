# OSULZER Mailbrain

![OSULZER Mailbrain: deine Mails, bereit für KI-Agents](docs/images/hero.png)

[English](README.md) | Deutsch

Mailbrain holt deine Mails per IMAP in eine lokale Datenbank und macht jedes Postfach und jeden Anhang
durchsuchbar, nach Stichwort und nach Bedeutung. Claude Code, Claude Desktop und andere KI-Agents
verbinden sich über MCP und können suchen, lesen, Entwürfe schreiben, senden, verschieben oder
weiterleiten, aber nur so weit, wie du es erlaubst. Jeder Schritt steht in einem Aktivitätsprotokoll,
aus dem du ihn rückgängig machen kannst.

Ein kostenloses Werkzeug von [OSULZER](https://www.osulzer.at) für Windows, macOS und Linux.

## Funktionen

- **Suche über alle Konten und Anhänge:** Volltext- und semantische Suche (lokales
  Embedding-Modell), Text aus PDF, Word, Excel, PowerPoint und Textdateien, neueste Mails zuerst
- **MCP-Server für Agents:** 22 Werkzeuge, um Mails, Unterhaltungen und Anhänge zu suchen, aufzulisten
  und zu lesen, Entwürfe und Antworten anzulegen, zu senden, mit Anhängen weiterzuleiten, zu
  verschieben, zu archivieren, in den Papierkorb zu legen, zu markieren und als bearbeitet zu vermerken
- **Agent-Mails fallen im Mailprogramm auf:** Entwürfe von Agents liegen ungelesen im Entwurfsordner, und je Postfach kannst du ein Schlagwort festlegen, das Mailbrain an Agent-Entwürfe und an die Kopie gesendeter Agent-Mails in Gesendet setzt
- **Einfache Formatierung in Agent-Mails:** Agents können fett (`**…**`), kursiv (`*…*`), unterstrichen (`<u>…</u>`), Überschriften (`#`, `##`, `###`) und Listen mit Punkten oder Nummern (`- `, `1. `) setzen; die Mail enthält das als echte Formatierung, die Nur-Text-Fassung kommt ohne die Zeichen aus
- **Rechte-Stufen je Agent und Konto** (kein Zugriff, nur lesen, Entwürfe, voll) und eine Liste
  **erlaubter Empfänger**: An andere senden Agents nie
- **Aktivitätsprotokoll** mit dem Namen des Agents bei jedem Aufruf; Verschieben, Archivieren,
  Papierkorb und Markierungen lassen sich 7 Tage lang rückgängig machen
- **Spam-Filter** (ein Schalter je Postfach, standardmäßig aus): Mail, die neu im Posteingang
  ankommt, bewertet das Sprachmodell, das in den Einstellungen für die Spam-Entscheidung gewählt ist
  (OpenAI-kompatibel, z. B. ein lokales LM Studio), mit einem Wert von 0 bis 100, nie ältere Mails und
  nie Mails, die anderswo schon gelesen oder beantwortet wurden; das Modell bekommt Absender, Betreff
  und etwa die ersten 2.000 Zeichen, keine Anhänge, und die Einstellungen warnen, wenn der Server
  nicht auf einem privaten Host liegt. Absender, an die du geschrieben hast, werden nie bewertet. Ein
  Regler je Postfach („Verschieben ab ... %“, 50 bis 100, Standard 80) legt fest, ab welchem Wert eine
  Mail verschoben wird (in einen Spam-Ordner, den du je Postfach wählen kannst); Mails werden nur
  verschoben, nie gelöscht, niedrigere Werte bleiben liegen. Die Spam-Seite des Postfachs listet die
  letzten 100 Bewertungen mit Zeit, Absender, Betreff, Wert, Begründung des Modells und ob die Mail
  verschoben wurde. Jede Verschiebung steht mit der Begründung des Modells im Aktivitätsprotokoll;
  „Kein Spam“ holt die Mail dort innerhalb von 7 Tagen zurück und macht den Absender bekannt. Die
  Startseite zählt die Verschiebungen von heute, optional spielt ein Ton, wenn Mail verschoben wurde
- **Schreibstil:** je Konto eine formelle und eine persönliche Schreibanleitung aus deinen gesendeten
  Mails, damit Agents wie du schreiben
- **Anweisungen für Agents**, allgemein und je Konto, die jeder Agent zu Beginn liest
- Mehrere Signaturen je Konto, Übernahme aus Thunderbird und dem klassischen Outlook (Windows) oder
  eine Signatur, die bei jeder Mail aus einer `.html`- oder `.txt`-Datei gelesen wird: Änderungen an
  der Datei gelten sofort, Bilder im Ordner der Datei werden eingebettet, und lässt sich die Datei
  nicht lesen, lehnt Mailbrain die Mail ab, statt sie ohne Signatur abzulegen
- Mehrere Konten, Gmail-Vorgabe, Start beim Anmelden (im Infobereich), automatische Updates von GitHub
  (signiert), Oberfläche auf Deutsch und Englisch

<img src="docs/images/screenshot-overview.png" width="800" alt="Seite Übersicht mit der Seitenleiste, zwei aktuellen Konten, den letzten Agent-Aktionen und der Einrichtung zum Verbinden eines Agents">

## Installation

Die Datei für dein System gibt es beim [neuesten Release](https://github.com/OSULZER/osulzer-mailbrain/releases/latest).
Die Builds sind noch nicht codesigniert.

### Windows

1. `…_x64-setup.exe` herunterladen und starten.
2. Windows SmartScreen kann warnen, dass die App unbekannt ist: **Weitere Informationen** →
   **Trotzdem ausführen**.
3. Das Setup installiert Mailbrain für deinen Benutzer, zusammen mit der stdio-Brücke für Agents.
   Mailbrain startet beim Anmelden und läuft beim Schließen des Fensters im Infobereich weiter.

### macOS

1. `…_aarch64.dmg` (Apple Silicon, macOS 13.4 oder neuer) herunterladen, öffnen und Mailbrain nach
   **Programme** ziehen. Für Intel-Macs gibt es noch keinen Build.
2. Die App ist nicht von Apple notarisiert. Beim ersten Start blockiert macOS sie: in
   **Systemeinstellungen → Datenschutz & Sicherheit** bei der Meldung zu Mailbrain auf
   **Dennoch öffnen** klicken.

### Linux

1. `…_amd64.AppImage` herunterladen (dann `chmod +x` und starten) oder `…_amd64.deb`
   (`sudo apt install ./…_amd64.deb`).
2. Passwörter und Schlüssel liegen im Schlüsselbund des Systems; dafür braucht es einen Secret Service
   (GNOME Keyring oder KWallet).

Das AppImage aktualisiert sich selbst; beim `.deb` verweist Mailbrain stattdessen auf die Downloadseite.

## Erste Schritte

1. **Konto verbinden:** E-Mail-Adresse, IMAP-Server und Passwort (Gmail: als Anbieter **Gmail** wählen
   und ein App-Passwort verwenden). IMAP braucht TLS auf Port 993, der Versand SMTP mit TLS oder
   STARTTLS. Das Passwort kommt in den Schlüsselbund des Betriebssystems, nicht in die Datenbank.
2. Beim ersten Start lädt Mailbrain einmalig sein Embedding-Modell herunter (etwa 465 MB).
3. Mailbrain ruft im Hintergrund ab und indexiert, neueste Mails zuerst; die Suche funktioniert schon
   währenddessen. Bei großen Postfächern kann der erste Durchlauf Stunden dauern. Neue Mails werden
   alle 2 Minuten abgerufen. Wie viele Rechenkerne die semantische Suche nutzt, stellst du auf der
   Übersicht unter **Details zu Abruf und Index** ein.

Beim ersten Start führt ein kurzer Assistent durch Sprache, Anbieter, Anmeldung mit Verbindungstest,
Indexierung und das Verbinden des ersten Agents (für das gerade verbundene Postfach ist Stufe 1 Nur lesen vorgewählt):

<img src="docs/images/screenshot-wizard.png" width="800" alt="Einrichtungsassistent, Schritt Anmelden: Gmail-Adresse und App-Passwort eingetragen, der Verbindungstest meldet 1.840 Mails in 12 Ordnern und dass der Versand funktioniert">

Weitere Konten: **Einstellungen → Konten verwalten → Konto hinzufügen**.

## Agents verbinden

In der Seitenleiste unter **Agents** einen Namen eingeben und **Agent hinzufügen** klicken. Mailbrain
zeigt den Zugangsschlüssel einmal an, zusammen mit der fertigen Einrichtung zum Kopieren. Beim
Hinzufügen wählst du, welche Postfächer der Agent sehen darf und mit welcher Stufe. Jeder Agent
bekommt einen eigenen Schlüssel, den du dort jederzeit entziehen kannst.

<img src="docs/images/screenshot-agents.png" width="800" alt="Seite Agents nach dem Hinzufügen eines Agents: der einmal angezeigte Zugangsschlüssel, der Befehl für Claude Code mit Schaltfläche zum Kopieren und das JSON für andere Clients mit Schaltfläche zum Kopieren und der Anfang des Formulars mit einer Stufe je Postfach">

**Empfohlen: die stdio-Brücke** `mailbrain-mcp-stdio`, die mit der App installiert wird. Sie übersteht
Neustarts und startet Mailbrain, wenn es nicht läuft. Claude Code (die App zeigt den vollen Pfad):

```sh
claude mcp add mailbrain --env MAILBRAIN_TOKEN=<schlüssel> -- "<pfad zu mailbrain-mcp-stdio>"
```

Andere Clients (Claude Desktop, Cursor …), unter **Andere Clients (stdio)**:

```json
{
  "mcpServers": {
    "mailbrain": {
      "command": "<pfad zu mailbrain-mcp-stdio>",
      "env": { "MAILBRAIN_TOKEN": "<schlüssel>" }
    }
  }
}
```

**Alternative über HTTP** (die App muss laufen):

```sh
claude mcp add --transport http mailbrain http://127.0.0.1:47600/mcp --header "Authorization: Bearer <schlüssel>"
```

Ein guter erster Auftrag an den Agent: `get_instructions` aufrufen, dann `list_emails` mit
`unprocessed_only` abarbeiten und jede Mail mit `mark_processed` abschließen. Vor dem ersten
automatischen Durchlauf **Bisherige Mails als bearbeitet markieren** wählen (**Einstellungen**,
Kontoseite **Bearbeitet-Markierung**), damit der Agent nicht den ganzen Posteingang abarbeitet.
Die Bearbeitet-Markierung gehört zum Postfach: Jeder Agent, der das Postfach sehen darf, sieht sie,
ein Agent ohne Zugriff darauf nicht.
Auf derselben Seite legst du unter **Schlagwort für Agent-Mails** ein Schlagwort für Entwürfe und gesendete Mails von Agents fest; Thunderbird zeigt es farbig an, sobald du dort ein Schlagwort mit genau diesem Namen anlegst. Lehnt der Mailserver das Schlagwort ab, wird die Mail ohne Schlagwort gespeichert, und der Agent erfährt das. Gmail legt gesendete Mails selbst ab, dort bekommen gesendete Mails kein Schlagwort.

## Rechte-Stufen und erlaubte Empfänger

Jeder Agent hat für jedes Konto seine eigene Stufe. So kann ein „Second Brain“-Agent ein Postfach nur
lesen, während ein Schreib-Agent im selben Postfach Entwürfe anlegen darf. Neue Agents starten ohne
Zugriff, und ein Postfach ohne Freigabe ist für den Agent unsichtbar. Die Stufen stellst du beim
Hinzufügen eines Agents ein (der Assistent beim ersten Start wählt für das gerade verbundene Postfach
vorab 1 Nur lesen), später auf der Seite **Agents** oder je Konto unter **Einstellungen →
Rechte & Empfänger**. Die Stufen 0 bis 2 gelten sofort; die Stufe 3 Voll muss man an jeder dieser
Stellen erst bestätigen. Die Stufe wird bei jedem Aufruf geprüft.
Beim Update von einer älteren Version behält jeder Agent die Stufe, die sein Konto vorher hatte, damit
bestehende Einrichtungen weiter funktionieren.

| Stufe | Agents dürfen |
|---|---|
| 0 Kein Zugriff | nichts; das Konto erscheint für den Agent nicht |
| 1 Nur lesen | Mails, Unterhaltungen und Anhangstext suchen und lesen, Anweisungen und Stilproben lesen, Mails als bearbeitet markieren |
| 2 Entwürfe anlegen | zusätzlich Entwürfe und Antwortentwürfe anlegen, Anhänge in einen Ordner speichern, Schreibanleitungen speichern |
| 3 Voll: senden, verschieben, markieren, Papierkorb | zusätzlich senden, weiterleiten, verschieben, archivieren, in den Papierkorb legen, gelesen und markiert setzen |

`send_email` und `forward_email` senden nur, wenn jeder Empfänger (An, Cc, Bcc) auf der Liste
**Erlaubte Empfänger** des Kontos steht: volle Adressen oder ganze Domains (`@example.com`). Sonst wird
nichts gesendet; die Mail wird als Entwurf gespeichert, und die Antwort nennt die gesperrten Adressen.
Agents können die Liste nicht ändern. Endgültig gelöscht wird nie etwas; der Papierkorb ist ein
Verschieben in einen Ordner.

## Schreibstil

Unter **Einstellungen → Schreibstil** (je Konto) erstellt Mailbrain aus dem Gesendet-Ordner zwei
Anleitungen, **Formell** und **Persönlich**, die Agents mit `get_instructions` bekommen. Erzeugt werden
sie entweder über ein **Sprachmodell** (**Einstellungen → Sprachmodelle**: einen oder mehrere Server
hinzufügen, jeder OpenAI-kompatible Dienst, auch lokale wie LM Studio oder Ollama, mit Name, Adresse und
optionalem API-Schlüssel; dann je Aufgabe, **Schreibstil** und **Spam-Entscheidung**, Server und Modell
wählen; für die Spam-Entscheidung genügt ein kleines, schnelles Modell) oder über deinen **Verbundenen
Agenten**. Du kannst sie bearbeiten und neu erzeugen. Ein Endpunkt aus einer früheren Version wird beim
Update als erster Server übernommen.

<img src="docs/images/screenshot-writing-style.png" width="800" alt="Einstellungen zum Schreibstil mit einer formellen Anleitung aus gesendeten Mails">

## Datenschutz

- Deine Mails bleiben auf deinem Rechner: Datenbank, Suchindex und Vektoren liegen im Datenordner der
  App (unter Windows `%APPDATA%\at.osulzer.mailbrain`). Passwörter und API-Schlüssel liegen im
  Schlüsselbund des Systems.
- Das Embedding-Modell läuft lokal. Ins Internet geht neben deinen Mailservern und der Update-Prüfung
  bei GitHub nur der Download des Modells (Hugging Face).
- Mailtext verlässt deinen Rechner nur in drei Fällen: Beim Erzeugen eines Schreibstils gehen Auszüge
  der gesendeten Mails an den Sprachmodell-Server, den du wählst (ein lokales LM Studio oder Ollama
  behält sie auf deinem Rechner; liegt der Dienst nicht in deinem Netz, warnt die Seite); bei
  eingeschaltetem Spam-Filter gehen Absender, Betreff und etwa die ersten 2.000 Zeichen des Textes
  jeder neuen Mail im Posteingang an den Server, den du für die Spam-Entscheidung gewählt hast
  (auch hier behält ihn ein Server in deinem Netz auf deinem Rechner, sonst warnt die Seite); und ein
  Agent, den du verbindest, bekommt, was er liest.
- Der MCP-Server lauscht nur auf `127.0.0.1` und weist jede Anfrage ohne gültigen Zugangsschlüssel ab.

## Systemvoraussetzungen

- Windows (x64), macOS 13.4 oder neuer (Apple Silicon), Linux x86_64 mit glibc 2.39 oder neuer (etwa
  Ubuntu 24.04, Debian 13)
- Speicherplatz: das Embedding-Modell 465 MB, dazu je 10.000 Mails etwa 200 MB Datenbank und etwa 70 MB
  Vektorindex (gemessen mit 107.000 Mails und 60.000 Anhängen: 2,2 GB Datenbank, 718 MB Vektoren). Vor
  einer Umstellung der Datenbank legt Mailbrain eine Sicherungskopie daneben ab; ältere Sicherungen
  kann man löschen.
- Arbeitsspeicher: beim Indexieren meist einige hundert MB, im Leerlauf weniger.
- IMAP mit implizitem TLS (Port 993); SMTP mit TLS oder STARTTLS. Noch kein IMAP IDLE.
- Die Übernahme von Signaturen aus Thunderbird und Outlook gibt es nur unter Windows.

## Updates

Mailbrain fragt einmal am Tag bei GitHub nach (**Einstellungen → Updates**, **Automatisch nach Updates
suchen**) und installiert ein Update nur mit gültiger Signatur.

## Selbst bauen

Voraussetzungen: Rust 1.96, Node.js und pnpm 11, die [Tauri-Voraussetzungen](https://tauri.app/start/prerequisites/)
für dein System und `protoc` (unter Windows: `powershell -File scripts/setup-protoc.ps1`).

```sh
pnpm install
pnpm app:dev                         # Entwicklungs-Build (eigene Identität, Schlüsselbund und Port 47601)
pnpm build && pnpm test              # Oberfläche bauen und testen
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

Die Integrationstests gegen einen GreenMail-Server brauchen Docker:

```sh
docker compose -f docker-compose.test.yml up -d
cargo test -p mailbrain-core --test greenmail -- --ignored --test-threads=1
docker compose -f docker-compose.test.yml down
```

Die Installationspakete mit der stdio-Brücke baut GitHub Actions, siehe
[.github/workflows/release.yml](.github/workflows/release.yml).

## Lizenz

Apache-2.0 mit der „Commons Clause“: Nutzung, auch gewerblich, Änderung und Weitergabe sind erlaubt;
Mailbrain selbst oder eine Dienstleistung, die im Wesentlichen daraus besteht, zu verkaufen, ist nicht
erlaubt. Der Name „OSULZER“ und das OSULZER-Logo sind nicht mitlizenziert und dürfen für geänderte
Fassungen nicht verwendet werden. Details in [LICENSE](LICENSE) und [NOTICE](NOTICE). Die Lizenzen der
Fremdbibliotheken stehen in `THIRD-PARTY-LICENSES.html` bei jedem Release.

---

Entwickelt von [OSULZER](https://www.osulzer.at).
