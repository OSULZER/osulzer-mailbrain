// Stands in for '@tauri-apps/api/core' in the demo build (see vite.config.ts): every command the
// shown views call answers with invented data from demo-data.ts.
import type {
  AccessLevel, AccountAccess, AgentAccess, AttachmentSettings, AutostartStatus, CreatedClient, InstructionsSettings, LanguageInfo, LlmSettings,
  McpClient, UpdateStatus,
} from '../../../../ui/src/api';
import {
  ACCOUNTS, ACTIVITY, CLAUDE_CODE, CREATED_AT, DEMO_LANG, DEMO_TOKEN, INDEX, STYLE, accountSettings, messageView,
} from './demo-data';

type Args = Record<string, unknown> | undefined;

/** The clients so far; "Add agent" in the agents shot appends one. */
const demoState: { clients: McpClient[]; access: Map<number, Map<number, AccessLevel>> } = {
  clients: [CLAUDE_CODE],
  // Level of each client per mailbox (client id -> account id -> level); a missing entry is 0.
  access: new Map([[CLAUDE_CODE.id, new Map<number, AccessLevel>([[1, 2], [2, 1]])]]),
};

const LANGUAGE: LanguageInfo = { setting: DEMO_LANG, effective: DEMO_LANG, system: DEMO_LANG };

const UPDATE: UpdateStatus = {
  current: '0.1.0', enabled: true, available: null, notes: null, dismissed: false,
  install_kind: 'self_update', last_checked: null, error: null,
  release_url: 'https://www.osulzer.at',
};

const AUTOSTART: AutostartStatus = { enabled: true, available: true };

const ATTACHMENTS: AttachmentSettings = {
  max_mb: 25, save_dir: null, default_save_dir: 'C:\\Users\\demo\\Downloads\\Mailbrain',
  cache_bytes: INDEX.storage.attachment_cache_bytes, cache_limit_bytes: 1_000_000_000,
};

const INSTRUCTIONS: InstructionsSettings = { general: null };

const LLM: LlmSettings = {
  base_url: 'http://127.0.0.1:1234/v1', model: 'qwen3-30b-a3b', has_api_key: false, is_private: true,
  char_budget: 60_000, no_thinking: true,
};

/** Switches of the check shots (`?accounts=0` first start, `?update=1` notice, `?dev=1` identity warning). */
const flags = new URLSearchParams(location.search);

const handlers: Record<string, (args: Args) => unknown> = {
  get_language: () => LANGUAGE,
  set_ui_language: () => LANGUAGE,
  get_status: () => (flags.get('accounts') === '0' ? [] : ACCOUNTS),
  add_account: () => ACCOUNTS[0],
  get_index_status: () => INDEX,
  set_embed_threads: () => INDEX,
  list_activity: (args) => {
    const kind = args?.kind as string | null | undefined;
    const before = args?.beforeId as number | null | undefined;
    return ACTIVITY.filter((e) => (!kind || e.kind === kind) && (before == null || e.id < before));
  },
  get_activity_unseen: () => 0,
  mark_activity_seen: () => null,
  get_message_view: (args) => messageView(Number(args?.messageId)),
  list_mcp_clients: () => demoState.clients,
  create_mcp_client: (args): CreatedClient => {
    const client: McpClient = {
      id: demoState.clients.length + 1, name: String(args?.name ?? ''),
      created_at: CREATED_AT, last_used_at: null, revoked_at: null,
    };
    demoState.clients = [...demoState.clients, client];
    const grants = (args?.access ?? []) as Array<{ accountId: number; level: AccessLevel }>;
    demoState.access.set(client.id, new Map(grants.map((g) => [g.accountId, g.level])));
    return { client, token: DEMO_TOKEN };
  },
  get_update_status: () => (flags.get('update') === '1' ? { ...UPDATE, available: '0.2.0', notes: 'Demo notes' } : UPDATE),
  check_for_update: () => UPDATE,
  set_update_check: () => UPDATE,
  check_account: () => ({ folders: 12, inbox_messages: 1840, smtp: 'ok' }),
  get_build_info: () => ({ dev: flags.get('dev') === '1', release_identity: true }),
  get_autostart: () => AUTOSTART,
  set_autostart: () => AUTOSTART,
  get_client_access: (args): AccountAccess[] => {
    const own = demoState.access.get(Number(args?.clientId));
    return ACCOUNTS.map((a) => ({ account_id: a.account_id, address: a.address, level: own?.get(a.account_id) ?? 0 }));
  },
  get_account_access: (): AgentAccess[] => [
    { client_id: 1, name: 'Claude Desktop', level: 2 },
    { client_id: 2, name: 'Cursor', level: 1 },
  ],
  get_account_settings: (args) => accountSettings(Number(args?.accountId)),
  get_style_settings: () => STYLE,
  set_style_generator: () => STYLE,
  get_attachment_settings: () => ATTACHMENTS,
  get_instructions_settings: () => INSTRUCTIONS,
  get_llm_settings: () => LLM,
  list_llm_models: () => ['qwen3-30b-a3b', 'gemma-3-12b'],
  list_signature_candidates: () => [],
};

const warned = new Set<string>();

export async function invoke<T>(cmd: string, args?: Args): Promise<T> {
  const handler = handlers[cmd];
  if (!handler) {
    if (!warned.has(cmd)) {
      warned.add(cmd);
      console.warn(`[demo] no fake for command "${cmd}"; answering null`);
    }
    return null as T;
  }
  // A copy, so a view that changes what it got never changes the demo data.
  return structuredClone(handler(args)) as T;
}
