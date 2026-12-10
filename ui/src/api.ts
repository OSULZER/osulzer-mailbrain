import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import type { Code } from './i18n/codes';
import { messageText, t } from './i18n';

export type SyncState = 'idle' | 'syncing' | 'error' | 'auth_failed';

export interface AccountStatus {
  account_id: number;
  address: string;
  sync_state: SyncState;
  last_sync_at: number | null;
  last_error: UiMessage | null;
  total_messages: number;
  headers_synced: number;
  text_synced: number;
  text_failed: number;
  /** Locations whose message has its cleaned text (index stage done). */
  indexed: number;
  /** Attachments whose text is or will be read, those done and those unreadable. */
  attachments_total: number;
  attachments_done: number;
  attachments_failed: number;
  /** Attachments above the size limit of the background extraction (not in the total). */
  attachments_skipped_size: number;
}

/** Mirrors the serialized fields of `AddAccountInput` in src-tauri/src/commands.rs. */
export interface AddAccountInput {
  address: string;
  imap_host: string;
  imap_port: number;
  username: string;
  password: string;
  /** Optional outgoing server; the account form sends these only when its SMTP host is filled in. */
  smtp_host?: string;
  smtp_port?: number;
  smtp_security?: SmtpSecurity;
}

export type SmtpCheck = 'ok' | 'failed' | 'not_configured';

/** Mirrors `AccountCheck` in src-tauri/src/commands.rs: the result of testing an account without saving it. */
export interface AccountCheck {
  folders: number;
  inbox_messages: number;
  smtp: SmtpCheck;
}

export type SmtpSecurity = 'tls' | 'starttls' | 'plain';

export interface SmtpSettings {
  host: string;
  port: number;
  security: SmtpSecurity;
}

/** Mirrors `SignatureSetting` (src-tauri/src/commands_settings/mod.rs): `Signature` (crates/core/src/db/signatures.rs) plus `image_count`. */
export interface Signature {
  id: number;
  account_id: number;
  name: string;
  text: string;
  html: string | null;
  is_default: boolean;
  created_at: number;
  /** Where an imported signature came from; `null` for signatures typed in the app. */
  source: 'thunderbird' | 'outlook' | null;
  /** A file the signature is read from each time a mail is composed; `null`: text and HTML above. */
  file_path: string | null;
  /** Inline images stored with the signature. */
  image_count: number;
}

/** Mirrors `CandidateView` (src-tauri/src/commands_settings/signature_import.rs): a signature found in Thunderbird or Outlook; no file paths. */
export interface SignatureCandidate {
  id: string;
  source: 'thunderbird' | 'outlook';
  name: string;
  address: string | null;
  /** The first 500 characters of the text. */
  text_preview: string;
  has_html: boolean;
  image_count: number;
  /** Images that are not imported, each with the reason. */
  skipped_images: { file: string; reason: UiMessage }[];
}

/** Mirrors `AllowedRecipient`; `entry` is `name@firma.at` or `@firma.at`. */
export interface AllowedRecipient {
  id: number;
  account_id: number;
  entry: string;
  created_at: number;
}

export type UiLanguageSetting = 'system' | 'de' | 'en';

/** Mirrors `UpdateStatus` (src-tauri/src/updates.rs). */
export interface UpdateStatus {
  current: string;
  enabled: boolean;
  available: string | null;
  notes: string | null;
  /** The user dismissed the notice for exactly the `available` version. */
  dismissed: boolean;
  install_kind: 'self_update' | 'download_page';
  /** Unix seconds of the last check in this run of the app. */
  last_checked: number | null;
  error: UiMessage | null;
  release_url: string;
}

/** Mirrors `BuildInfo` (src-tauri/src/build_info.rs). */
export interface BuildInfo {
  /** A debug build. */
  dev: boolean;
  /** The app identifier is the release one. */
  release_identity: boolean;
}

/** Mirrors `AutostartStatus` (src-tauri/src/startup.rs). */
export interface AutostartStatus {
  enabled: boolean;
  /** False in a dev build: the switch cannot be used there. */
  available: boolean;
}

/** Mirrors `LanguageInfo` (src-tauri/src/commands_settings/language.rs). */
export interface LanguageInfo {
  setting: UiLanguageSetting;
  effective: 'de' | 'en';
  system: 'de' | 'en';
}

/** Mirrors `AccountSettings` (src-tauri/src/commands_settings/mod.rs). */
export interface AccountSettings {
  display_name: string | null;
  smtp: SmtpSettings | null;
  signatures: Signature[];
  allowed_recipients: AllowedRecipient[];
  /** Trash, archive, drafts, sent and junk, in that order. */
  folder_roles: FolderRoleSetting[];
  /** Folders that can be chosen for a role (no INBOX); a trash folder only as trash, a junk folder only as junk. */
  folders: FolderChoice[];
  /** The user's additional instructions for agents on this account. */
  instructions: string | null;
  /** Also set the IMAP keyword `$Bearbeitet` on the server. */
  processed_keyword: boolean;
  /** IMAP keyword for agent drafts and the Sent copy of agent mail; `null`: none. */
  agent_keyword: string | null;
  /** Language of the texts Mailbrain adds to outgoing mail; `null`: like the UI. */
  mail_language: 'de' | 'en' | null;
}

/** Mirrors `InstructionsSettings`: the app-wide instructions for agents. */
export interface InstructionsSettings {
  general: string | null;
}

export type FolderRole = 'inbox' | 'sent' | 'drafts' | 'trash' | 'junk' | 'archive';
export type ChoosableRole = 'trash' | 'archive' | 'drafts' | 'sent' | 'junk';

/** Mirrors `FolderRoleSetting`; `source` says where the folder comes from. */
export interface FolderRoleSetting {
  role: ChoosableRole;
  folder_id: number | null;
  folder_path: string | null;
  source: 'override' | 'server' | 'name' | 'none';
}

/** Mirrors `FolderChoice`. */
export interface FolderChoice {
  id: number;
  path: string;
  role: FolderRole | null;
}

export type ActivityKind = 'read' | 'write';

/** Mirrors `ActivityEntry` (crates/core/src/db/activity.rs). `ts` is unix seconds. */
export interface ActivityEntry {
  id: number;
  ts: number;
  client_name: string;
  tool: string;
  kind: ActivityKind;
  account_id: number | null;
  message_id: number | null;
  params_json: string;
  ok: boolean;
  result: UiMessage;
  message_subject: string | null;
  message_from: string | null;
  /** A write entry that can still be undone (within 7 days, not yet undone). */
  undo_available: boolean;
  undone: boolean;
}

/** Mirrors `Client` (crates/core/src/db/clients.rs); the token is never part of it. */
export interface McpClient {
  id: number;
  name: string;
  created_at: number;
  last_used_at: number | null;
  revoked_at: number | null;
}

/** Level per agent and mailbox: 0 no access, 1 read, 2 drafts, 3 full. */
export type AccessLevel = 0 | 1 | 2 | 3;

/** Mirrors `AgentAccess` (src-tauri/src/commands.rs): one live agent on one mailbox. */
export interface AgentAccess {
  client_id: number;
  name: string;
  level: AccessLevel;
}

/** Mirrors `AccountAccess`: one mailbox for one agent. */
export interface AccountAccess {
  account_id: number;
  address: string;
  level: AccessLevel;
}

/** Grant requested when an agent is created (camelCase: it is a command argument). */
export interface AccessGrant {
  accountId: number;
  level: AccessLevel;
}

/** Mirrors `CreatedClient`; `token` exists only in this one answer. */
export interface CreatedClient {
  client: McpClient;
  token: string;
}

/** Mirrors `IndexStatus` (crates/core/src/query/read.rs). */
export interface IndexStatus {
  messages: number;
  indexed: number;
  pending_index: number;
  failed_index: number;
  pending_embed: number;
  failed_embed: number;
}

/** Mirrors `AttachmentSettings` (src-tauri/src/commands_settings/attachment_settings.rs); every attachment command answers with it. */
export interface AttachmentSettings {
  max_mb: number;
  /** The chosen folder; `null` while the default is used. */
  save_dir: string | null;
  default_save_dir: string;
  cache_bytes: number;
  cache_limit_bytes: number;
}

export type ModelState = 'missing' | 'loading' | 'ready' | 'unloaded' | 'failed';

export interface Storage {
  db_bytes: number;
  vectors_bytes: number;
  model_bytes: number;
  attachment_cache_bytes: number;
}

/** Mirrors `IndexOverview` in src-tauri/src/commands.rs; also the `index-changed` payload. */
export interface IndexOverview {
  index: IndexStatus;
  model_state: ModelState;
  mcp_url: string | null;
  mcp_error: UiMessage | null;
  /** Installed path of the stdio bridge; null in a dev build without it. */
  stdio_path: string | null;
  vectors_error: UiMessage | null;
  storage: Storage;
  model_expected_bytes: number;
  /** `threads` is the effective setting; `logical_cpus` the upper bound of the choice. */
  compute: { device: string; threads: number; logical_cpus: number };
  usage: { memory_bytes: number; cpu_percent: number };
}

/** Mirrors `MessageView`; `date` is unix seconds. */
export interface MessageView {
  subject: string | null;
  from: string | null;
  date: number | null;
  text: string;
}

export type StyleRegister = 'formal' | 'personal';
export type StyleGenerator = 'agent' | 'endpoint';

/** Mirrors `StyleGuide`; times are unix seconds. */
export interface StyleGuide {
  account_id: number;
  register: StyleRegister;
  text: string;
  source: 'agent' | 'endpoint' | 'manual';
  model: string | null;
  sample_count: number | null;
  generated_at: number | null;
  edited_by_user: boolean;
  updated_at: number;
}

/** Mirrors `JobView`: one generation job of an account. */
export interface JobView {
  register: StyleRegister;
  state: 'running' | 'done' | 'error';
  message: UiMessage | null;
  /** Where a running job stands; `null` once it has ended. */
  progress: JobProgress | null;
}

/** Mirrors `ProgressView`. */
export interface JobProgress {
  phase: 'queued' | 'collecting' | 'reading' | 'writing';
  /** Unix milliseconds when this register's run began; `null` while queued. */
  started_ms: number | null;
  mails: number;
  /** Length of the prompt in characters. */
  chars: number;
  thinking_chars: number;
  answer_chars: number;
}

/** Mirrors `StyleSettings`. */
export interface StyleSettings {
  generator: StyleGenerator;
  endpoint_ready: boolean;
  guides: StyleGuide[];
  jobs: JobView[];
}

/** Mirrors `LlmServerView` (src-tauri/src/commands_llm.rs); the API key itself never reaches the window. */
export interface LlmServer {
  id: number;
  name: string;
  base_url: string;
  has_key: boolean;
  /** The host is local or in a private network, so mails stay in the network. */
  private: boolean;
  /** The tasks (`style`, `spam`) that use the server. */
  used_by: string[];
}

/** The task names the backend uses. */
export type LlmTask = 'style' | 'spam';

/** Mirrors `TaskView`: the server and model of one task. */
export interface LlmTaskView {
  server_id: number;
  model: string;
  /** Requests ask the model not to think first. */
  no_thinking: boolean;
}

/** Mirrors `LlmTasks`. */
export interface LlmTasks {
  style: LlmTaskView | null;
  spam: LlmTaskView | null;
  /** Character budget for the mails shown to the style generator. */
  char_budget: number;
}

/** Mirrors `Rating` (crates/core/src/db/spam.rs): one rating of the spam model; `ts` is unix seconds. */
export interface SpamRating {
  id: number;
  ts: number;
  from_addr: string;
  subject: string | null;
  /** 0 to 100; `null`: the answer held no usable score. */
  score: number | null;
  moved: boolean;
  reason: string;
}

/** Mirrors `SpamSettings` (src-tauri/src/commands_spam.rs): the spam filter of one account. */
export interface SpamSettings {
  enabled: boolean;
  /** An endpoint and a model are set: the filter can be switched on. */
  endpoint_set: boolean;
  /** The endpoint is on a private host: mail content stays local. */
  endpoint_private: boolean;
  /** The mailbox moves mail rated at or above this value (50 to 100). */
  threshold: number;
  /** Path of the junk folder; `null`: there is none and the filter moves nothing. */
  junk_folder: string | null;
  /** The junk folder is the inbox itself (a wrong choice): the filter moves nothing. */
  junk_is_inbox: boolean;
  /** The global sound switch. */
  sound: boolean;
  /** Mails of the account still queued for the check (with attempts left). */
  waiting: number;
}

/** Mirrors `SpamCount`: mails the filter moved for one account today and that were not taken back. */
export interface SpamCount {
  account_id: number;
  moved: number;
}

// Tauri 2 camelCases the top-level command arguments (account_id -> accountId); the fields
// inside the `input` struct keep their serde names.
export const api = {
  checkAccount: (input: AddAccountInput) => invoke<AccountCheck>('check_account', { input }),
  addAccount: (input: AddAccountInput) => invoke<AccountStatus>('add_account', { input }),
  removeAccount: (id: number) => invoke<void>('remove_account', { accountId: id }),
  updatePassword: (id: number, password: string) =>
    invoke<void>('update_password', { accountId: id, password }),
  getStatus: () => invoke<AccountStatus[]>('get_status'),
  syncNow: (id: number) => invoke<void>('sync_now', { accountId: id }),
  getAttachmentSettings: () => invoke<AttachmentSettings>('get_attachment_settings'),
  setAttachmentMaxMb: (mb: number) => invoke<AttachmentSettings>('set_attachment_max_mb', { mb }),
  /** `null` (or blank) goes back to the default folder. */
  setAttachmentSaveDir: (path: string | null) =>
    invoke<AttachmentSettings>('set_attachment_save_dir', { path }),
  clearAttachmentCache: () => invoke<AttachmentSettings>('clear_attachment_cache'),
  getInstructionsSettings: () => invoke<InstructionsSettings>('get_instructions_settings'),
  /** `null` (or blank) clears the text. */
  setGeneralInstructions: (text: string | null) =>
    invoke<InstructionsSettings>('set_general_instructions', { text }),
  setAccountInstructions: (id: number, text: string | null) =>
    invoke<AccountSettings>('set_account_instructions', { accountId: id, text }),
  setProcessedKeyword: (id: number, enabled: boolean) =>
    invoke<AccountSettings>('set_processed_keyword', { accountId: id, enabled }),
  /** `null` (or blank) clears the keyword for agent mail. */
  setAgentKeyword: (id: number, keyword: string | null) =>
    invoke<AccountSettings>('set_agent_keyword', { accountId: id, keyword }),
  /** Marks every mail of the account without a processed mark (locally); answers how many. */
  markAllProcessed: (id: number) => invoke<number>('mark_all_processed', { accountId: id }),
  getIndexStatus: () => invoke<IndexOverview>('get_index_status'),
  setEmbedThreads: (threads: number) => invoke<IndexOverview>('set_embed_threads', { threads }),
  /** `kind` undefined lists both kinds; `beforeId` pages to entries older than that id. */
  listActivity: (kind?: ActivityKind, beforeId?: number) =>
    invoke<ActivityEntry[]>('list_activity', { kind: kind ?? null, beforeId: beforeId ?? null }),
  /** Agent actions newer than the last one seen (the Activity badge). */
  getActivityUnseen: () => invoke<number>('get_activity_unseen'),
  /** Marks the activity up to `id` as seen; the backend ignores an id older than the stored one. */
  markActivitySeen: (id: number) => invoke<void>('mark_activity_seen', { id }),
  getMessageView: (messageId: number) => invoke<MessageView>('get_message_view', { messageId }),
  listMcpClients: () => invoke<McpClient[]>('list_mcp_clients'),
  /** `access` defaults to no grants; the agent then sees no mailbox. */
  createMcpClient: (name: string, access: AccessGrant[] = []) =>
    invoke<CreatedClient>('create_mcp_client', { name, access }),
  /** Every live agent with its level on the mailbox (0 = none), sorted by name. */
  getAccountAccess: (accountId: number) =>
    invoke<AgentAccess[]>('get_account_access', { accountId }),
  /** Every mailbox with the agent's level on it (0 = none). */
  getClientAccess: (clientId: number) => invoke<AccountAccess[]>('get_client_access', { clientId }),
  /** Level 0 removes the grant. */
  setAccess: (clientId: number, accountId: number, level: AccessLevel) =>
    invoke<void>('set_access', { clientId, accountId, level }),
  revokeMcpClient: (clientId: number) => invoke<void>('revoke_mcp_client', { clientId }),
  getLanguage: () => invoke<LanguageInfo>('get_language'),
  setUiLanguage: (setting: UiLanguageSetting) =>
    invoke<LanguageInfo>('set_ui_language', { setting }),
  getUpdateStatus: () => invoke<UpdateStatus>('get_update_status'),
  checkForUpdate: () => invoke<UpdateStatus>('check_for_update'),
  setUpdateCheck: (on: boolean) => invoke<UpdateStatus>('set_update_check', { on }),
  dismissUpdate: (version: string) => invoke<UpdateStatus>('dismiss_update', { version }),
  installUpdate: () => invoke<void>('install_update'),
  openReleasePage: () => invoke<void>('open_release_page'),
  getBuildInfo: () => invoke<BuildInfo>('get_build_info'),
  getAutostart: () => invoke<AutostartStatus>('get_autostart'),
  setAutostart: (on: boolean) => invoke<AutostartStatus>('set_autostart', { on }),
  getAccountSettings: (id: number) =>
    invoke<AccountSettings>('get_account_settings', { accountId: id }),
  saveSmtp: (id: number, host: string, port: number, security: SmtpSecurity, test: boolean) =>
    invoke<AccountSettings>('save_smtp', { accountId: id, host, port, security, test }),
  setDisplayName: (id: number, name: string | null) =>
    invoke<AccountSettings>('set_display_name', { accountId: id, name }),
  setMailLanguage: (accountId: number, language: 'de' | 'en' | null) =>
    invoke<AccountSettings>('set_mail_language', { accountId, language }),
  /** `filePath`: read the signature from this file each time a mail is composed. */
  createSignature: (id: number, name: string, text: string, html: string | null, filePath: string | null = null) =>
    invoke<AccountSettings>('create_signature', { accountId: id, name, text, html, filePath }),
  /** `filePath` `null` clears the file. */
  updateSignature: (id: number, signatureId: number, name: string, text: string, html: string | null, filePath: string | null = null) =>
    invoke<AccountSettings>('update_signature', { accountId: id, signatureId, name, text, html, filePath }),
  deleteSignature: (id: number, signatureId: number) =>
    invoke<AccountSettings>('delete_signature', { accountId: id, signatureId }),
  setDefaultSignature: (id: number, signatureId: number) =>
    invoke<AccountSettings>('set_default_signature', { accountId: id, signatureId }),
  listSignatureCandidates: () => invoke<SignatureCandidate[]>('list_signature_candidates'),
  /** `name` null takes the name of the found signature. */
  importSignature: (id: number, candidateId: string, name: string | null) =>
    invoke<AccountSettings>('import_signature', { accountId: id, candidateId, name }),
  addAllowedRecipient: (id: number, entry: string) =>
    invoke<AccountSettings>('add_allowed_recipient', { accountId: id, entry }),
  removeAllowedRecipient: (id: number, recipientId: number) =>
    invoke<AccountSettings>('remove_allowed_recipient', { accountId: id, recipientId }),
  /** `folderId` null returns to automatic detection. */
  setFolderRole: (id: number, role: ChoosableRole, folderId: number | null) =>
    invoke<AccountSettings>('set_folder_role', { accountId: id, role, folderId }),
  /** Answers with the summary of what was undone. */
  undoAction: (activityId: number) => invoke<UiMessage>('undo_action', { activityId }),
  getStyleSettings: (id: number) => invoke<StyleSettings>('get_style_settings', { accountId: id }),
  setStyleGenerator: (id: number, generator: StyleGenerator) =>
    invoke<StyleSettings>('set_style_generator', { accountId: id, generator }),
  saveStyleGuideText: (id: number, register: StyleRegister, text: string) =>
    invoke<StyleSettings>('save_style_guide_text', { accountId: id, register, text }),
  resetStyleGuideEdit: (id: number, register: StyleRegister) =>
    invoke<StyleSettings>('reset_style_guide_edit', { accountId: id, register }),
  /** `overwriteEdited`: the user confirmed replacing the hand-edited guides as they are now. */
  generateStyleGuides: (id: number, registers: StyleRegister[], overwriteEdited: boolean) =>
    invoke<StyleSettings>('generate_style_guides', { accountId: id, registers, overwriteEdited }),
  listLlmServers: () => invoke<LlmServer[]>('list_llm_servers'),
  /** `key`: `null` or empty adds the server without a key. */
  addLlmServer: (name: string, baseUrl: string, key: string | null) =>
    invoke<LlmServer>('add_llm_server', { name, baseUrl, key }),
  /** Changes name and address; key and task assignments stay. */
  updateLlmServer: (id: number, name: string, baseUrl: string) =>
    invoke<LlmServer>('update_llm_server', { id, name, baseUrl }),
  /** `null` removes the stored key. */
  setLlmServerKey: (id: number, key: string | null) => invoke<void>('set_llm_server_key', { id, key }),
  /** Refused with `llm_server_in_use` while a task uses the server. */
  removeLlmServer: (id: number) => invoke<void>('remove_llm_server', { id }),
  listLlmServerModels: (id: number) => invoke<string[]>('list_llm_server_models', { id }),
  /**
   * With a model one short question is asked of it; with `null` only the model list is fetched.
   * `task` `spam` sends the request under the same answer cap as the spam filter.
   */
  testLlmServer: (id: number, model: string | null, task?: LlmTask) =>
    invoke<UiMessage>('test_llm_server', { id, model, task: task ?? null }),
  getLlmTasks: () => invoke<LlmTasks>('get_llm_tasks'),
  /** `serverId` and `model` both `null` clears the task. */
  setLlmTask: (task: LlmTask, serverId: number | null, model: string | null, noThinking: boolean) =>
    invoke<void>('set_llm_task', { task, serverId, model, noThinking }),
  setStyleCharBudget: (value: number) => invoke<void>('set_style_char_budget', { value }),
  getSpamSettings: (accountId: number) => invoke<SpamSettings>('get_spam_settings', { accountId }),
  /** Refused with `spam_no_endpoint` when switching on without an endpoint and a model. */
  setSpamFilter: (accountId: number, on: boolean) => invoke<SpamSettings>('set_spam_filter', { accountId, on }),
  /** `value` from 50 to 100, else refused with `spam_threshold_range`. */
  setSpamThreshold: (accountId: number, value: number) =>
    invoke<SpamSettings>('set_spam_threshold', { accountId, value }),
  /** The last 100 ratings of the mailbox, newest first. */
  getSpamRatings: (accountId: number) => invoke<SpamRating[]>('get_spam_ratings', { accountId }),
  /** The sound switch applies to all accounts. */
  setSpamSound: (on: boolean) => invoke<void>('set_spam_sound', { on }),
  /** One entry for every account with the filter on (also with 0), none for the others; `since` is unix seconds. */
  getSpamToday: (since: number) => invoke<SpamCount[]>('get_spam_today', { since }),
  onStatus: (cb: (s: AccountStatus[]) => void): Promise<() => void> =>
    listen<AccountStatus[]>('status-changed', (e) => cb(e.payload)),
  onIndex: (cb: (o: IndexOverview) => void): Promise<() => void> =>
    listen<IndexOverview>('index-changed', (e) => cb(e.payload)),
  onStyleChanged: (cb: (accountId: number) => void): Promise<() => void> =>
    listen<{ account_id: number }>('style-changed', (e) => cb(e.payload.account_id)),
  onUpdateAvailable: (cb: (status: UpdateStatus) => void): Promise<() => void> =>
    listen<UpdateStatus>('update-available', (e) => cb(e.payload)),
  onActivity: (cb: () => void): Promise<() => void> => listen('activity-changed', () => cb()),
  /** The spam filter moved a mail; the payload is the bare account id. */
  onSpamMoved: (cb: (accountId: number) => void): Promise<() => void> =>
    listen<number>('spam-moved', (e) => cb(e.payload)),
  /** The spam filter wrote a rating, moved or not; the payload is the bare account id. */
  onSpamRated: (cb: (accountId: number) => void): Promise<() => void> =>
    listen<number>('spam-rated', (e) => cb(e.payload)),
};

/** A translatable message from the backend; `params` is omitted when empty. */
export interface UiMessage {
  code: Code;
  /** A parameter may itself be a message (a cause, a counted noun). */
  params?: Record<string, string | number | UiMessage>;
}

function isUiMessage(e: unknown): e is UiMessage {
  return typeof e === 'object' && e !== null && typeof (e as { code?: unknown }).code === 'string';
}

/** Commands reject with a `UiMessage` (or a legacy string); anything else gets a generic text. */
export function errorText(e: unknown): string {
  if (isUiMessage(e)) return messageText(e);
  return typeof e === 'string' && e !== '' ? e : t('error.unexpected');
}
