// Invented demo data for the screenshots. No real mail, people or accounts: the company is
// "Musterfirma GmbH", every address uses example.com / example.org / example.net.
import type {
  AccountSettings, AccountStatus, ActivityEntry, IndexOverview, McpClient, MessageView, StyleSettings,
} from '../../../../ui/src/api';
import { ACTIVITY_DE, FORMAL_GUIDE_DE, MAILS_DE, PERSONAL_GUIDE_DE, accountSettingsDe } from './demo-data-de';

/** `?lang=de` shows the German UI with the German data from demo-data-de.ts; anything else English. */
export const DEMO_LANG: 'de' | 'en' = new URLSearchParams(location.search).get('lang') === 'de' ? 'de' : 'en';
const DE = DEMO_LANG === 'de';

/** Local time, so the shots show the same clock on every machine. */
const at = (day: number, hour: number, minute: number): number =>
  Math.floor(new Date(2026, 10, day, hour, minute).getTime() / 1000);

const now = (): number => Math.floor(Date.now() / 1000);

export const ACCOUNTS: AccountStatus[] = [
  {
    account_id: 1,
    address: 'office@musterfirma.example.com',
    sync_state: 'idle',
    last_sync_at: now() - 90,
    last_error: null,
    total_messages: 18_432,
    headers_synced: 18_432,
    text_synced: 18_432,
    text_failed: 0,
    indexed: 18_432,
    attachments_total: 6_210,
    attachments_done: 6_210,
    attachments_failed: 0,
    attachments_skipped_size: 0,
  },
  {
    account_id: 2,
    address: 'anna.berger@example.org',
    sync_state: 'idle',
    last_sync_at: now() - 240,
    last_error: null,
    total_messages: 4_127,
    headers_synced: 4_127,
    text_synced: 4_127,
    text_failed: 0,
    indexed: 4_127,
    attachments_total: 1_384,
    attachments_done: 1_384,
    attachments_failed: 0,
    attachments_skipped_size: 0,
  },
];

const MESSAGES = ACCOUNTS.reduce((n, a) => n + a.total_messages, 0);

export const INDEX: IndexOverview = {
  index: { messages: MESSAGES, indexed: MESSAGES, pending_index: 0, failed_index: 0, pending_embed: 0, failed_embed: 0 },
  model_state: 'ready',
  mcp_url: 'http://127.0.0.1:47600/mcp',
  mcp_error: null,
  stdio_path: 'C:\\Users\\demo\\AppData\\Local\\OSULZER Mailbrain\\mailbrain-mcp-stdio.exe',
  vectors_error: null,
  storage: {
    db_bytes: 1_412_000_000,
    vectors_bytes: 96_500_000,
    model_bytes: 470_000_000,
    attachment_cache_bytes: 212_000_000,
  },
  model_expected_bytes: 470_000_000,
  compute: { device: 'CPU', threads: 4, logical_cpus: 16 },
  usage: { memory_bytes: 612_000_000, cpu_percent: 1.4 },
};

interface DemoMail extends MessageView {
  id: number;
  account_id: number;
}

/** The inbox the agent works on in the activity log. */
const MAILS_EN: DemoMail[] = [
  {
    id: 101, account_id: 1, date: at(27, 8, 41),
    subject: 'Request for quote: 40 office chairs, delivery to Graz',
    from: 'Thomas Weber <t.weber@example.com>',
    // One line per paragraph: the mail view wraps the text itself.
    text: [
      'Good morning,',
      'we are furnishing our new office in Graz and need a quote for 40 ergonomic office chairs, delivered and assembled by 15 January. A volume discount from 30 pieces would be welcome.',
      'Best regards',
      'Thomas Weber, Büro Weber KG',
    ].join('\n'),
  },
  {
    id: 102, account_id: 1, date: at(27, 8, 12),
    subject: 'Invoice 2026-1187 – payment reminder',
    from: 'Accounts <accounts@lieferant.example.net>',
    text: 'Dear customer,\n\nour invoice 2026-1187 of 30 October (EUR 2,418.60) is still open.\nPlease transfer the amount by 5 December.\n\nKind regards\nAccounts Receivable',
  },
  {
    id: 103, account_id: 1, date: at(26, 16, 55),
    subject: 'Lieferschein 88231 – Teillieferung',
    from: 'Logistik <versand@spedition.example.net>',
    text: 'Sehr geehrte Damen und Herren,\n\nanbei der Lieferschein zur Teillieferung (3 von 5 Paletten).\nDer Rest folgt am Montag.\n\nMit freundlichen Grüßen\nIhre Spedition',
  },
  {
    id: 104, account_id: 2, date: at(26, 15, 20),
    subject: 'Appointment on Thursday: project kick-off',
    from: 'Julia Hofer <julia.hofer@example.org>',
    text: 'Hi Anna,\n\ndoes Thursday at 10:00 work for the kick-off? I would book the small meeting room.\n\nCheers\nJulia',
  },
  {
    id: 105, account_id: 1, date: at(26, 14, 2),
    subject: 'Complaint: order 2026-0977 arrived damaged',
    from: 'Markus Lang <m.lang@example.com>',
    text: 'Hello,\n\ntwo of the six shelves we received yesterday are damaged (photos attached).\nPlease send replacements.\n\nRegards\nMarkus Lang',
  },
  {
    id: 106, account_id: 1, date: at(26, 11, 37),
    subject: 'Angebot Nr. 4471 – Rückfrage zu den Lieferzeiten',
    from: 'Petra Novak <p.novak@einkauf.example.com>',
    text: 'Guten Tag,\n\nkönnen Sie die Lieferzeit für Position 3 bestätigen? Wir planen die Montage in KW 51.\n\nDanke und schöne Grüße\nPetra Novak',
  },
  {
    id: 107, account_id: 1, date: at(26, 9, 15),
    subject: 'Newsletter: trade fair dates 2027',
    from: 'Messe Team <news@messe.example.net>',
    text: 'The dates for the 2027 trade fairs are online. Exhibitor registration opens in January.',
  },
  {
    id: 108, account_id: 2, date: at(25, 17, 48),
    subject: 'Re: Draft contract – comments from legal',
    from: 'Daniel Fischer <d.fischer@example.org>',
    text: 'Hi Anna,\n\nlegal is fine with sections 1 to 6; their comments on section 7 (liability) are in the attachment.\n\nBest\nDaniel',
  },
  {
    id: 109, account_id: 1, date: at(25, 13, 30),
    subject: 'Order confirmation 2026-1203',
    from: 'Shop <orders@buerobedarf.example.com>',
    text: 'Thank you for your order. Expected delivery: 28 November.',
  },
  {
    id: 110, account_id: 1, date: at(25, 10, 4),
    subject: 'Change of address: new warehouse from 1 December',
    from: 'Sabine Gruber <s.gruber@partner.example.com>',
    text: 'Dear partners,\n\nfrom 1 December please send all deliveries to our new warehouse at Industriestraße 12.\n\nKind regards\nSabine Gruber',
  },
  {
    id: 111, account_id: 2, date: at(24, 16, 10),
    subject: 'Travel expenses October',
    from: 'HR <hr@example.org>',
    text: 'Hi Anna, please submit your October travel expenses by Friday.',
  },
  {
    id: 112, account_id: 1, date: at(24, 9, 22),
    subject: 'Wartungstermin Kopierer',
    from: 'Service <service@kopiertechnik.example.net>',
    text: 'Unser Techniker kommt am Dienstag zwischen 8 und 10 Uhr zur Wartung.',
  },
];

export const MAILS: DemoMail[] = DE ? MAILS_DE : MAILS_EN;

const mail = (id: number) => MAILS.find((m) => m.id === id)!;

function entry(
  id: number, ts: number, tool: string, kind: 'read' | 'write', result: ActivityEntry['result'],
  messageId: number | null = null, over: Partial<ActivityEntry> = {},
): ActivityEntry {
  const m = messageId === null ? null : mail(messageId);
  return {
    id, ts, client_name: 'Claude Code', tool, kind,
    account_id: m?.account_id ?? 1, message_id: messageId, params_json: '{}', ok: true, result,
    message_subject: m?.subject ?? null, message_from: m?.from?.replace(/ <.*>$/, '') ?? null,
    undo_available: ['move_email', 'archive_email', 'delete_email', 'set_flags'].includes(tool), undone: false, ...over,
  };
}

/** Newest first, like the backend's `list_activity`. */
export const ACTIVITY: ActivityEntry[] = [
  entry(40, at(27, 9, 4), 'reply_draft', 'write', { code: 'reply_draft_created' }, 101),
  entry(39, at(27, 9, 3), 'get_style_samples', 'read', { code: 'style_samples_read', params: { n: 12 } }),
  entry(38, at(27, 9, 3), 'get_thread', 'read', { code: 'thread_read' }, 101),
  entry(37, at(27, 9, 2), 'search_emails', 'read', { code: 'result_hits', params: { n: 7 } }, null, {
    params_json: DE ? ACTIVITY_DE.searchQuery : '{"query":"Büro Weber office chairs quote"}',
  }),
  entry(36, at(27, 9, 2), 'get_email', 'read', { code: 'mail_read' }, 101),
  entry(35, at(27, 9, 1), 'mark_processed', 'write', { code: 'processed_marked' }, 102),
  entry(34, at(27, 9, 1), 'set_flags', 'write', { code: 'flag_marked' }, 102),
  entry(33, at(27, 9, 0), 'get_email', 'read', { code: 'mail_read' }, 102),
  entry(32, at(27, 8, 59), 'archive_email', 'write', { code: 'archived' }, 107),
  entry(31, at(27, 8, 59), 'list_emails', 'read', { code: 'result_mails', params: { n: 12 } }),
  entry(30, at(26, 17, 6), 'create_draft', 'write', { code: 'draft_created' }, null, {
    account_id: 2, message_subject: DE ? ACTIVITY_DE.draftSubject : 'Kick-off on Thursday – agenda', message_from: null,
  }),
  entry(29, at(26, 17, 5), 'get_email', 'read', { code: 'mail_read' }, 104),
  entry(28, at(26, 16, 58), 'move_email', 'write', { code: 'moved', params: { folder: DE ? ACTIVITY_DE.movedTo : 'Deliveries' } }, 103, {
    undo_available: false, undone: true,
  }),
  entry(27, at(26, 14, 9), 'reply_draft', 'write', { code: 'reply_draft_created' }, 105),
  entry(26, at(26, 14, 8), 'search_emails', 'read', { code: 'result_hits', params: { n: 3 } }),
  entry(25, at(26, 11, 40), 'get_email', 'read', { code: 'mail_read' }, 106),
];

export function messageView(id: number): MessageView {
  const m = mail(id);
  return { subject: m.subject, from: m.from, date: m.date, text: m.text };
}

export const CLAUDE_CODE: McpClient = {
  id: 1, name: 'Claude Code', created_at: at(12, 10, 30), last_used_at: at(27, 9, 4), revoked_at: null,
};

/** When the agents shot adds its client (after the activity above). */
export const CREATED_AT = at(27, 9, 20);

/** An invented token in the backend's format (`mb_` + base64url). */
export const DEMO_TOKEN = 'mb_Zm9yLWRlbW8tb25seS1ub3QtYS1yZWFsLWtleQ';

const FORMAL_GUIDE = [
  'Tone: courteous and factual, short sentences, no filler.',
  'Greeting: "Dear Mr Weber," / "Dear Ms Novak," – with a first name only if the customer used one.',
  'Structure: thank them in one line, answer each question in its own paragraph, end with the next step (date, delivery, call).',
  'Prices and dates always with units: "EUR 1,240.00 excl. VAT", "by 15 January".',
  'German mail is answered in German ("Sehr geehrter Herr …", "Mit freundlichen Grüßen").',
  'Sign-off: "Kind regards" followed by the default signature.',
].join('\n');

const PERSONAL_GUIDE = [
  'Tone: friendly and direct, first names, contractions are fine.',
  'Greeting: "Hi Julia," – sign-off "Cheers, Anna" or "Best, Anna".',
  'Keep it to a few lines; suggest a concrete time instead of asking open questions.',
].join('\n');

export const STYLE: StyleSettings = {
  generator: 'endpoint',
  endpoint_ready: true,
  guides: [
    {
      account_id: 1, register: 'formal', text: DE ? FORMAL_GUIDE_DE : FORMAL_GUIDE, source: 'endpoint', model: 'qwen3-30b-a3b',
      sample_count: 38, generated_at: at(20, 14, 12), edited_by_user: false, updated_at: at(20, 14, 12),
    },
    {
      account_id: 1, register: 'personal', text: DE ? PERSONAL_GUIDE_DE : PERSONAL_GUIDE, source: 'endpoint', model: 'qwen3-30b-a3b',
      sample_count: 21, generated_at: at(20, 14, 15), edited_by_user: false, updated_at: at(20, 14, 15),
    },
  ],
  jobs: [],
};

export function accountSettings(accountId: number): AccountSettings {
  const settings = accountSettingsEn(accountId);
  return DE ? { ...settings, ...accountSettingsDe(accountId) } : settings;
}

function accountSettingsEn(accountId: number): AccountSettings {
  return {
    display_name: accountId === 1 ? 'Musterfirma GmbH' : 'Anna Berger',
    smtp: { host: 'smtp.example.com', port: 465, security: 'tls' },
    signatures: [{
      id: accountId * 10, account_id: accountId, name: 'Default',
      text: accountId === 1 ? 'Kind regards\nMusterfirma GmbH\nMusterstraße 1 · 8010 Graz' : 'Best\nAnna Berger',
      html: null, is_default: true, created_at: at(12, 10, 0), source: null, image_count: 0,
    }],
    allowed_recipients: [{ id: 1, account_id: accountId, entry: '@musterfirma.example.com', created_at: at(12, 10, 0) }],
    folder_roles: [
      { role: 'trash', folder_id: 3, folder_path: 'Trash', source: 'server' },
      { role: 'archive', folder_id: 4, folder_path: 'Archive', source: 'server' },
      { role: 'drafts', folder_id: 5, folder_path: 'Drafts', source: 'server' },
      { role: 'sent', folder_id: 6, folder_path: 'Sent', source: 'server' },
    ],
    folders: [
      { id: 3, path: 'Trash', role: 'trash' },
      { id: 4, path: 'Archive', role: 'archive' },
      { id: 5, path: 'Drafts', role: 'drafts' },
      { id: 6, path: 'Sent', role: 'sent' },
      { id: 7, path: 'Deliveries', role: null },
    ],
    instructions: null,
    processed_keyword: true,
    agent_keyword: null,
    mail_language: null,
  };
}
