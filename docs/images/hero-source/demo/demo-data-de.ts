// German demo data for `?lang=de`: the same shape as the English set in demo-data.ts, for a small
// business in Austria. Invented only: Musterfirma GmbH, example.com / example.org / example.net.
import type { AccountSettings } from '../../../../ui/src/api';

/** Local time, so the shots show the same clock on every machine. */
const at = (day: number, hour: number, minute: number): number =>
  Math.floor(new Date(2026, 10, day, hour, minute).getTime() / 1000);

export const MAILS_DE = [
  {
    id: 101, account_id: 1, date: at(27, 8, 41),
    subject: 'Anfrage: 40 Bürostühle, Lieferung nach Graz',
    from: 'Thomas Weber <t.weber@example.com>',
    // One line per paragraph: the mail view wraps the text itself.
    text: [
      'Guten Morgen,',
      'wir richten unser neues Büro in Graz ein und brauchen ein Angebot für 40 ergonomische Bürostühle, geliefert und montiert bis 15. Jänner. Über einen Mengenrabatt ab 30 Stück würden wir uns freuen.',
      'Mit freundlichen Grüßen',
      'Thomas Weber, Büro Weber KG',
    ].join('\n'),
  },
  {
    id: 102, account_id: 1, date: at(27, 8, 12),
    subject: 'Rechnung 2026-1187: Zahlungserinnerung',
    from: 'Buchhaltung <buchhaltung@lieferant.example.net>',
    text: 'Sehr geehrte Damen und Herren,\n\nunsere Rechnung 2026-1187 vom 30.10.2026 (EUR 2.418,60) ist noch offen.\nBitte überweisen Sie den Betrag bis 05.12.2026.\n\nMit freundlichen Grüßen\nIhre Buchhaltung',
  },
  {
    id: 103, account_id: 1, date: at(26, 16, 55),
    subject: 'Lieferschein 88231: Teillieferung',
    from: 'Logistik <versand@spedition.example.net>',
    text: 'Sehr geehrte Damen und Herren,\n\nanbei der Lieferschein zur Teillieferung (3 von 5 Paletten).\nDer Rest folgt am Montag.\n\nMit freundlichen Grüßen\nIhre Spedition',
  },
  {
    id: 104, account_id: 2, date: at(26, 15, 20),
    subject: 'Termin am Donnerstag: Projektstart',
    from: 'Julia Hofer <julia.hofer@example.org>',
    text: 'Hallo Anna,\n\npasst dir Donnerstag um 10:00 für den Projektstart? Ich würde den kleinen Besprechungsraum reservieren.\n\nLG\nJulia',
  },
  {
    id: 105, account_id: 1, date: at(26, 14, 2),
    subject: 'Reklamation: Bestellung 2026-0977 beschädigt angekommen',
    from: 'Markus Lang <m.lang@example.com>',
    text: 'Guten Tag,\n\nzwei der sechs Regale, die gestern geliefert wurden, sind beschädigt (Fotos im Anhang).\nBitte schicken Sie Ersatz.\n\nMit freundlichen Grüßen\nMarkus Lang',
  },
  {
    id: 106, account_id: 1, date: at(26, 11, 37),
    subject: 'Angebot Nr. 4471: Rückfrage zu den Lieferzeiten',
    from: 'Petra Novak <p.novak@einkauf.example.com>',
    text: 'Guten Tag,\n\nkönnen Sie die Lieferzeit für Position 3 bestätigen? Wir planen die Montage in KW 51.\n\nDanke und schöne Grüße\nPetra Novak',
  },
  {
    id: 107, account_id: 1, date: at(26, 9, 15),
    subject: 'Newsletter: Messetermine 2027',
    from: 'Messe Team <news@messe.example.net>',
    text: 'Die Termine der Messen 2027 sind online. Die Anmeldung für Aussteller beginnt im Jänner.',
  },
  {
    id: 108, account_id: 2, date: at(25, 17, 48),
    subject: 'AW: Vertragsentwurf, Anmerkungen der Rechtsabteilung',
    from: 'Daniel Fischer <d.fischer@example.org>',
    text: 'Hallo Anna,\n\ndie Rechtsabteilung ist mit Punkt 1 bis 6 einverstanden, ihre Anmerkungen zu Punkt 7 (Haftung) sind im Anhang.\n\nLG\nDaniel',
  },
  {
    id: 109, account_id: 1, date: at(25, 13, 30),
    subject: 'Auftragsbestätigung 2026-1203',
    from: 'Shop <bestellung@buerobedarf.example.com>',
    text: 'Danke für Ihre Bestellung. Voraussichtliche Lieferung: 28.11.2026.',
  },
  {
    id: 110, account_id: 1, date: at(25, 10, 4),
    subject: 'Adressänderung: neues Lager in Niederösterreich ab 1. Dezember',
    from: 'Sabine Gruber <s.gruber@partner.example.com>',
    text: 'Liebe Partner,\n\nab 1. Dezember bitte alle Lieferungen an unser neues Lager in der Industriestraße 12 schicken.\n\nMit freundlichen Grüßen\nSabine Gruber',
  },
  {
    id: 111, account_id: 2, date: at(24, 16, 10),
    subject: 'Reisekosten Oktober',
    from: 'Personal <personal@example.org>',
    text: 'Hallo Anna, bitte reich deine Reisekosten für Oktober bis Freitag ein.',
  },
  {
    id: 112, account_id: 1, date: at(24, 9, 22),
    subject: 'Wartungstermin Kopierer in Wien',
    from: 'Service <service@kopiertechnik.example.net>',
    text: 'Unser Techniker kommt am Dienstag zwischen 8 und 10 Uhr zur Wartung.',
  },
];

/** The parts of the activity log that carry text of their own. */
export const ACTIVITY_DE = {
  searchQuery: '{"query":"Büro Weber Bürostühle Angebot"}',
  draftSubject: 'Projektstart am Donnerstag: Tagesordnung',
  movedTo: 'Lieferungen',
};

export const FORMAL_GUIDE_DE = [
  'Ton: höflich und sachlich, kurze Sätze, keine Floskeln.',
  'Anrede: "Sehr geehrter Herr Weber," / "Sehr geehrte Frau Novak,", per Du nur, wenn der Kunde selbst duzt.',
  'Aufbau: in einer Zeile danken, jede Frage in einem eigenen Absatz beantworten, mit dem nächsten Schritt schließen (Termin, Lieferung, Anruf).',
  'Preise und Termine immer mit Einheit: "EUR 1.240,00 exkl. USt.", "bis 15. Jänner".',
  'Englische Mails werden auf Englisch beantwortet ("Dear Mr ...", "Kind regards").',
  'Gruß: "Mit freundlichen Grüßen", danach die Standardsignatur.',
].join('\n');

export const PERSONAL_GUIDE_DE = [
  'Ton: freundlich und direkt, per Du, Vornamen.',
  'Anrede: "Hallo Julia,", Gruß "LG Anna" oder "Liebe Grüße, Anna".',
  'Wenige Zeilen; lieber eine konkrete Uhrzeit vorschlagen als offen fragen.',
].join('\n');

export function accountSettingsDe(accountId: number): Partial<AccountSettings> {
  return {
    signatures: [{
      id: accountId * 10, account_id: accountId, name: 'Standard',
      text: accountId === 1 ? 'Mit freundlichen Grüßen\nMusterfirma GmbH\nMusterstraße 1 · 8010 Graz' : 'LG\nAnna Berger',
      html: null, is_default: true, created_at: at(12, 10, 0), source: null, image_count: 0,
    }],
    folder_roles: [
      { role: 'trash', folder_id: 3, folder_path: 'Papierkorb', source: 'server' },
      { role: 'archive', folder_id: 4, folder_path: 'Archiv', source: 'server' },
      { role: 'drafts', folder_id: 5, folder_path: 'Entwürfe', source: 'server' },
      { role: 'sent', folder_id: 6, folder_path: 'Gesendet', source: 'server' },
    ],
    folders: [
      { id: 3, path: 'Papierkorb', role: 'trash' },
      { id: 4, path: 'Archiv', role: 'archive' },
      { id: 5, path: 'Entwürfe', role: 'drafts' },
      { id: 6, path: 'Gesendet', role: 'sent' },
      { id: 7, path: 'Lieferungen', role: null },
    ],
  };
}
