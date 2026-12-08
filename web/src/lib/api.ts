// The pxd REST API (rust/pxd/src/api.rs). Same-origin; the session cookie is HttpOnly, and every
// request that changes something carries the X-PXD header pxd requires (CSRF).
export type Alarm = 'none' | 'warning' | 'critical';
/** `certificate`: tokens only, which may install HTTPS certificates and nothing else. */
export type Role = 'admin' | 'operator' | 'viewer' | 'certificate';
export type Startup = 'on' | 'off' | 'last';

export interface Outlet {
  /** critical: never switched off, only cycled (its settings). */
  n: number; name: string; critical: boolean; on: boolean;
  current_a: number; voltage_v: number; power_factor: number; power_w: number; apparent_va: number;
  energy_wh: number; max_current_a: number; alarm: Alarm;
  last_change: number | null; last_change_by: string | null; pending: string | null;
  /** Identify: the LED blinks until this Unix time. blinking: as the board reads back (identify, or a current alarm). */
  identify_until: number | null; blinking: boolean;
}
export interface Inlet {
  voltage_v: number; frequency_hz: number; current_a: number; power_w: number;
  apparent_va: number; power_factor: number; energy_wh: number;
}
/** One of the controller's own alarms (they sound the beeper). `id` is stable while it stands. */
export interface ControllerAlarm { id: string; message: string; silenced: boolean }
export interface Controller {
  /** The controller board's temperature (°C); null if it can't be read. */
  temperature_c: number | null;
  /** on: sounding now; error: why the beeper can't be driven. */
  beeper: { on: boolean; alarms: ControllerAlarm[]; error: string | null };
}
export interface ControllerSettings { beeper: boolean; temperature_low_c: number; temperature_high_c: number }
export type SensorKind = 'temperature' | 'humidity' | 'air_pressure' | 'air_flow' | 'contact';
/** Measurements: normal or a threshold reached; contacts: normal or alarm (away from their normal state). */
export type SensorStatus =
  | 'normal' | 'below_lower_critical' | 'below_lower_warning' | 'above_upper_warning' | 'above_upper_critical'
  | 'alarm' | 'unavailable';
/** In the sensor's unit; null: off. An alarm clears once the value is `hysteresis` back inside. */
export interface Thresholds {
  lower_critical: number | null; lower_warning: number | null; upper_warning: number | null; upper_critical: number | null;
  hysteresis: number;
}
export type ContactType = 'contact' | 'smoke' | 'water' | 'vibration';
export interface ContactSettings { type: ContactType; normal: 'open' | 'closed' }
export interface SensorLocation { x: string; y: string; z: string }
/** An external 1-Wire sensor now (GET /sensors, and the stream). `id` is stable; `number` is stock's sensor ID. */
export interface Sensor {
  id: string; number: number; name: string; kind: SensorKind; channel: number; serial: string;
  device: string; chip: string | null; connected: boolean;
  /** °C, %, Pa or m/s; null for contacts and when unavailable. */
  value: number | null; unit: string;
  input: 'open' | 'closed' | null; contact?: ContactSettings | null;
  status: SensorStatus; since: number | null; last_seen: number | null;
}
/** A sensor with its settings (GET /sensors). */
export interface SensorView extends Sensor { location: SensorLocation; thresholds: Thresholds | null; contact: ContactSettings | null }
export interface SensorBus { ok: boolean; error: string | null; devices: number; unsupported: string[] }
export interface SensorPatch {
  name?: string; number?: number; location?: Partial<SensorLocation>; thresholds?: Partial<Thresholds>;
  contact?: Partial<ContactSettings>;
}
export interface LogEntry { t: number; kind: string; outlet: number | null; msg: string; by: string | null }
export interface Psoc { addr: number; hw_version: number; fw_version: number; ok: boolean; errors: number; reset_flag: number }
export interface System {
  hostname: string | null; network_trial_left_s: number | null; firmware_trial_left_s: number | null;
  model: string; firmware: string; uptime_s: number; time: number; inlet: Inlet; psocs: Psoc[];
  /** Why NeoPDU doesn't switch this unit's outlets, or null. */
  switching_refused: string | null;
  bus: { exchanges: number; no_reply: number; writes: number; writes_unacked: number }; polls: number; updated: number;
  /** What the front panel's displays show (null until the panel runs). */
  display: { channel: string; value: string } | null;
  controller: Controller;
}
/** About NeoPDU (GET /about): this build, its parts, the hardware. Versions are null when they can't be read. */
export interface AboutComponent { name: string; version: string | null; about: string; license: string }
export interface About {
  name: string; summary: string; version: string;
  commit: string | null; commit_time: number | null; modified: boolean | null;
  author: string; author_url: string | null; license: string; components: AboutComponent[];
  hardware: { board: string | null; cpu: string | null; bogomips: number | null; memory_kb: number | null; flash_kb: number | null };
  install: { pxd: string | null; pxd_written: number | null; kernel_image_written: number | null };
  /** The simulator: the system's parts and hardware are a sample. */
  simulated: boolean;
}
export interface OutletConfig {
  name: string; startup: Startup | null; cycle_delay_s: number | null;
  current_warn_a: number | null; current_crit_a: number | null;
  /** Never switched off, only cycled, and on at power-up: for the outlet that keeps the PDU on the network. */
  critical: boolean;
}
/** An "off" leaves critical outlets on: they're listed. */
export interface Accepted { accepted: boolean; left_on?: number[] }
export interface Config {
  model: string; outlets: OutletConfig[]; startup_default: Startup; sequence_delay_ms: number;
  cycle_delay_s: number; current_hysteresis_a: number; controller: ControllerSettings;
  /** The site's altitude (m): air pressure sensors correct for it. */
  altitude_m: number;
  /** IANA name ("Europe/London"): the PDU's local days, for daily totals. */
  timezone: string;
  /** Electricity price per kWh, and its ISO 4217 currency ("GBP"; blank: none shown). */
  price_per_kwh: number | null; currency: string;
}

/** Statistics (GET /stats): rolling windows, days in the PDU's timezone. */
export interface RangeStats {
  avg_w: number | null; min_w: number | null; peak_w: number | null; energy_wh: number; cost: number | null;
  /** The share of the range with data, 0-1. */
  coverage: number;
  /** Outlets: its share of the inlet's energy in the range, 0-1. */
  share?: number | null;
}
/** change: a fraction (0.12 = 12 % more); null when a window has too little data. */
export interface Change { now_w: number | null; before_w: number | null; change: number | null }
export interface TrendStats {
  /** [local midnight, Wh, average W, coverage 0-1], oldest first, today (partial) last. */
  days?: number[][];
  w_per_day: number | null; month_kwh: number | null; month_cost: number | null;
  /** The last 365 days' stored daily totals (today included), their cost and how many days have data. */
  year_kwh?: number | null; year_cost?: number | null; year_days?: number;
}
/** A year of daily totals (GET /history/daily): [local midnight, Wh, average W, coverage 0-1, peak W]. */
export interface Daily { timezone: string; inlet: number[][]; outlets: number[][][] }
export interface SeriesStats { range: RangeStats; compare: { day: Change; week: Change }; trend: TrendStats }
export interface Price { per_kwh: number; currency: string }
export interface StatsHead { now: number; hours: number; timezone: string; price: Price | null }
export interface Stats extends StatsHead { inlet: SeriesStats; outlets: (SeriesStats & { n: number })[] }
export interface OutletStats extends StatsHead, SeriesStats { n: number }
export type Res = '1m' | '15m' | '1h';
export interface Mqtt {
  /** tls: MQTT over TLS, the broker's certificate checked against `ca` (PEM) or, blank, the public CAs. */
  enabled: boolean; host: string; port: number; tls: boolean; ca: string; username: string; node_id: string; base_topic: string;
  discovery_prefix: string; interval_s: number; allow_switching: boolean; switch_outlets: number[] | null;
  password_set?: boolean; status?: string;
}
export const EVENT_KINDS = ['alarm', 'auth', 'bus', 'config', 'cycle', 'error', 'mqtt', 'psoc', 'sensor', 'switch', 'system'] as const;
export type EventKind = (typeof EVENT_KINDS)[number];
export interface NotifyStatus {
  state: 'disabled' | 'waiting' | 'ok' | 'error'; error: string | null; last_sent: number | null; queued: number; dropped: number;
}
export interface Syslog {
  enabled: boolean; host: string; port: number; transport: 'udp' | 'tcp' | 'tls'; ca: string; facility: number; kinds: string[];
  status?: NotifyStatus;
}
export interface Email {
  enabled: boolean; server: string; port: number; security: 'starttls' | 'tls' | 'none'; ca: string; username: string;
  from: string; to: string[]; kinds: string[]; password_set?: boolean; status?: NotifyStatus;
}
/** A group as saved: `id` is its stable address (API, MQTT topics, Home Assistant); new groups get one from their name. */
export interface GroupIn { id?: string; name: string; members: number[] }
export interface Group extends GroupIn {
  id: string;
  /** Members' live state: every member on, none, or some. */
  state: 'on' | 'off' | 'mixed'; on: number; pending: boolean; power_w: number; current_a: number;
}
export interface NetSettings { hostname: string; dhcp: boolean; address: string; gateway: string; dns: string[]; ntp: string[] }
export interface NetStatus {
  hostname: string | null; mac: string | null; link: { up: boolean; speed_mbps: number | null; duplex: string | null };
  source: 'dhcp' | 'static' | 'fallback' | null; address: string | null; gateway: string | null; dns: string[];
  lease_s: number | null; server: string | null; ntp: string[]; ntp_synced: boolean;
}
export interface Network {
  saved: NetSettings; trying: NetSettings | null; trial_left_s: number | null; next: NetSettings | null;
  rejected: NetSettings | null; status: NetStatus; trial_s: number;
}
export interface SshKey { id: string; kind: string; comment: string; fingerprint: string }
export interface Ssh {
  enabled: boolean; on: boolean; until_left_s: number | null; rescue: boolean; running: boolean; sessions: number;
  keys: SshKey[]; keys_saved: boolean; port: number; max_minutes: number;
}
export type ConsoleMode = 'off' | 'password' | 'open';
export interface SerialConsole { mode: ConsoleMode; password_set: boolean; way_back: boolean; error: string | null }
export interface User { name: string; role: Role; outlets: number[] | null; mfa: ('totp' | 'passkey')[] }
export interface Token { id: string; name: string; role: Role; outlets: number[] | null; created: number }
export interface Me { user: string; role: Role; outlets: number[] | null; recovery_left?: number | null }
/** Second steps: an authenticator app's code, a passkey, a recovery code. */
export type Method = 'totp' | 'passkey' | 'recovery';
export type LoginResult = Me | { second_step: { ticket: string; methods: Method[] } };
export interface PasskeyInfo { id: string; name: string; rp: string; added: number; used: number | null }
export interface Mfa {
  status: { totp: number | null; passkeys: PasskeyInfo[]; recovery_left: number };
  /** The host name passkeys work for here, or why they don't. */
  passkeys_here: string | null; passkeys_why_not: string | null;
}
type Answer = { id: string; clientDataJSON: string; authenticatorData: string; signature: string };
type Codes = { recovery_codes: string[] | null };

export interface CertInfo {
  subject: string; issuer: string; names: string[]; not_before: number; not_after: number;
  key: string; sha256: string; self_signed: boolean; chain: number;
}
export interface Tls { current: CertInfo; previous: CertInfo | null; hostname: string; served: boolean; notes: string[] }

export type BackupPart = 'settings' | 'network' | 'ssh' | 'accounts' | 'certificate' | 'passwords';
export interface RestorePreview {
  backup: { created: number; hostname: string; firmware: string; sealed: boolean };
  available: BackupPart[]; parts: BackupPart[]; changes: string[]; warnings: string[];
  applied: boolean; signed_out: boolean;
}

/** A build of pxd (and the web UI that comes with it). */
export interface Build { version: string; commit: string; built: number | null; modified: boolean }
export interface Firmware {
  running: Build;
  /** trial: a new version, from RAM; update: the one kept in the flash; system_image: the one built in. */
  running_from: 'trial' | 'update' | 'system_image';
  system_image: Build | null;
  /** The running kernel's release and build stamp; system_kernel: the stamp of the kernel on the flash. */
  kernel: string | null;
  kernel_build: string | null;
  system_kernel: string | null;
  update: { build: Build | null; at: number | null; by: string | null; signed: string | null; disabled: boolean } | null;
  /** system: a system update (its kernel is on trial too). */
  trial: { build: Build; kernel?: string | null; system: boolean; by: string; at: number; signed: string | null; left_s: number | null } | null;
  undone: { build: Build; kernel?: string | null; at: number; by: string; why?: string } | null;
  /** kernel: a system update's kernel (its build stamp). */
  staged: { build: Build; kernel: string | null; signed: string | null; unknown_signer: boolean; files: number; size: number; uploaded: number; by: string } | null;
  phase: 'idle' | 'restarting' | 'keeping' | 'failed';
  error: string | null;
  possible: boolean;
  trusted_keys: string[];
  free_kib: number | null;
  warnings?: string[];
  restarting?: boolean;
}

export class ApiError extends Error {
  constructor(public status: number, message: string) { super(message); }
}

async function call<T>(method: string, path: string, body?: unknown): Promise<T> {
  const res = await fetch(`/api/v1${path}`, {
    method,
    credentials: 'same-origin',
    headers: body === undefined ? { 'X-PXD': '1' } : { 'X-PXD': '1', 'Content-Type': 'application/json' },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  const text = await res.text();
  const data = text ? JSON.parse(text) : {};
  if (!res.ok) throw new ApiError(res.status, data.error ?? res.statusText);
  return data as T;
}

export const api = {
  setupNeeded: () => call<{ needed: boolean; passkey_login: boolean }>('GET', '/setup'),
  setup: (username: string, password: string) => call<Me>('POST', '/setup', { username, password }),
  login: (username: string, password: string) => call<LoginResult>('POST', '/auth/login', { username, password }),
  loginCode: (ticket: string, code: string) => call<Me>('POST', '/auth/login/code', { ticket, code }),
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  passkeyOptions: (ticket?: string) => call<any>('POST', '/auth/passkey/options', ticket ? { ticket } : {}),
  passkeyLogin: (a: Answer, ticket?: string) => call<Me>('POST', '/auth/passkey', { ...a, ticket }),
  mfa: () => call<Mfa>('GET', '/auth/mfa'),
  totpBegin: (password: string) => call<{ secret: string; uri: string }>('POST', '/auth/mfa/totp', { password }),
  totpConfirm: (code: string) => call<Codes>('POST', '/auth/mfa/totp/confirm', { code }),
  totpRemove: (password: string) => call('DELETE', '/auth/mfa/totp', { password }),
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  passkeyCreateOptions: (password: string) => call<any>('POST', '/auth/mfa/passkeys/options', { password }),
  passkeyAdd: (name: string, a: { clientDataJSON: string; attestationObject: string }) =>
    call<Codes & { passkey: PasskeyInfo }>('POST', '/auth/mfa/passkeys', { name, ...a }),
  passkeyRemove: (id: string, password: string) => call('DELETE', `/auth/mfa/passkeys/${encodeURIComponent(id)}`, { password }),
  newRecoveryCodes: (password: string) => call<Codes>('POST', '/auth/mfa/recovery', { password }),
  resetUserMfa: (name: string) => call('DELETE', `/users/${encodeURIComponent(name)}/mfa`),
  logout: () => call('POST', '/auth/logout'),
  me: () => call<Me>('GET', '/auth/me'),
  system: () => call<System>('GET', '/system'),
  about: () => call<About>('GET', '/about'),
  reboot: () => call('POST', '/system/reboot'),
  health: () => call<{ ok: boolean }>('GET', '/health'),
  network: () => call<Network>('GET', '/settings/network'),
  putNetwork: (n: NetSettings) => call<Network>('PUT', '/settings/network', n),
  discardNetwork: () => call<Network>('DELETE', '/settings/network/next'),
  dismissRejected: () => call<Network>('DELETE', '/settings/network/rejected'),
  keepNetwork: () => call<Network>('POST', '/settings/network/confirm'),
  undoNetwork: () => call('POST', '/settings/network/undo'),
  tls: () => call<Tls>('GET', '/settings/tls'),
  putTls: (certificate: string, key: string) => call<{ current: CertInfo; warnings: string[] }>('PUT', '/settings/tls', { certificate, key }),
  tlsPrevious: () => call<Tls>('POST', '/settings/tls/previous'),
  tlsSelfSigned: () => call<Tls>('POST', '/settings/tls/self-signed'),
  ssh: () => call<Ssh>('GET', '/settings/ssh'),
  setSsh: (enabled: boolean, minutes?: number) => call<Ssh>('PUT', '/settings/ssh', minutes ? { enabled, minutes } : { enabled }),
  addSshKey: (key: string) => call<Ssh>('POST', '/settings/ssh/keys', { key }),
  removeSshKey: (id: string) => call<Ssh>('DELETE', `/settings/ssh/keys/${encodeURIComponent(id)}`),
  serialConsole: () => call<SerialConsole>('GET', '/settings/console'),
  setSerialConsole: (mode: ConsoleMode, password?: string) =>
    call<SerialConsole>('PUT', '/settings/console', password ? { mode, password } : { mode }),
  forgetConsolePassword: () => call<SerialConsole>('DELETE', '/settings/console/password'),
  /** Every outlet's average power: [[t, W], ...] per outlet. */
  historyOutlets: (hours = 24, res: Res = '15m') =>
    call<{ res_s: number; outlets: number[][][] }>('GET', `/history/outlets?res=${res}&hours=${hours}`),
  stats: (hours: number) => call<Stats>('GET', `/stats?hours=${hours}`),
  outletStats: (n: number, hours: number) => call<OutletStats>('GET', `/outlets/${n}/stats?hours=${hours}`),
  timezones: () => call<{ timezones: string[] }>('GET', '/settings/timezones'),
  daily: (days = 366) => call<Daily>('GET', `/history/daily?days=${days}`),
  outlets: () => call<Outlet[]>('GET', '/outlets'),
  action: (n: number, action: 'on' | 'off' | 'cycle') => call<Accepted>('POST', `/outlets/${n}/actions`, { action }),
  bulk: (outlets: number[], action: 'on' | 'off' | 'cycle') => call('POST', '/outlets/actions', { outlets, action }),
  /** Blink the outlet's LED for this long (0 stops it). */
  identify: (n: number, seconds: number) => call<Accepted>('POST', `/outlets/${n}/actions`, { action: 'identify', seconds }),
  groupIdentify: (id: string, seconds: number) => call<Accepted>('POST', `/groups/${encodeURIComponent(id)}/actions`, { action: 'identify', seconds }),
  beeper: (action: 'silence' | 'test') => call('POST', '/beeper/actions', { action }),
  patchOutlet: (n: number, p: Partial<OutletConfig>) => call<OutletConfig>('PATCH', `/outlets/${n}`, p),
  history: (which: number | 'inlet', res: Res, hours: number) =>
    call<{ res_s: number; points: number[][] }>('GET', which === 'inlet' ? `/history/inlet?res=${res}&hours=${hours}` : `/outlets/${which}/history?res=${res}&hours=${hours}`),
  events: (since = 0, outlet?: number) => call<LogEntry[]>('GET', `/events?since=${since}${outlet ? `&outlet=${outlet}` : ''}`),
  settings: () => call<Config>('GET', '/settings'),
  patchSettings: (p: Partial<Config>) => call<Config>('PATCH', '/settings', p),
  mqtt: () => call<Mqtt>('GET', '/settings/mqtt'),
  patchMqtt: (p: Partial<Mqtt> & { password?: string | null }) => call<Mqtt>('PATCH', '/settings/mqtt', p),
  /** The backup file: its name (from Content-Disposition) and text. */
  backup: async (passphrase?: string) => {
    const res = await fetch('/api/v1/backup', {
      method: 'POST', credentials: 'same-origin',
      headers: { 'X-PXD': '1', 'Content-Type': 'application/json' },
      body: JSON.stringify(passphrase ? { passphrase } : {}),
    });
    const text = await res.text();
    if (!res.ok) throw new ApiError(res.status, (text && JSON.parse(text).error) || res.statusText);
    const name = /filename="([^"]+)"/.exec(res.headers.get('Content-Disposition') ?? '')?.[1] ?? 'neopdu-backup.json';
    return { name, text };
  },
  restore: (p: { backup: unknown; passphrase?: string; parts?: BackupPart[]; apply: boolean }) =>
    call<RestorePreview>('POST', '/backup/restore', p),
  firmware: () => call<Firmware>('GET', '/firmware'),
  /** The update file as it is (up to 7 MB). */
  uploadFirmware: async (f: File) => {
    const res = await fetch('/api/v1/firmware/upload', {
      method: 'POST', credentials: 'same-origin',
      headers: { 'X-PXD': '1', 'Content-Type': 'application/octet-stream' },
      body: f,
    });
    const text = await res.text();
    let data: { error?: string } = {};
    try { data = text ? JSON.parse(text) : {}; } catch { /* not JSON: the status says it */ }
    if (!res.ok) throw new ApiError(res.status, data.error ?? res.statusText);
    return data as Firmware;
  },
  discardFirmware: () => call<Firmware>('DELETE', '/firmware/staged'),
  installFirmware: (allow_unsigned: boolean) => call<Firmware>('POST', '/firmware/install', { allow_unsigned }),
  keepFirmware: () => call<Firmware>('POST', '/firmware/keep'),
  revertFirmware: () => call<Firmware>('POST', '/firmware/revert'),
  syslog: () => call<Syslog>('GET', '/settings/syslog'),
  patchSyslog: (p: Partial<Syslog>) => call<Syslog>('PATCH', '/settings/syslog', p),
  testSyslog: (p: Partial<Syslog>) => call<{ sent: boolean }>('POST', '/settings/syslog/test', p),
  email: () => call<Email>('GET', '/settings/email'),
  patchEmail: (p: Partial<Email> & { password?: string | null }) => call<Email>('PATCH', '/settings/email', p),
  testEmail: (p: Partial<Email> & { password?: string }) => call<{ sent: boolean }>('POST', '/settings/email/test', p),
  importStock: (p: { config?: string; system?: string; from_flash?: boolean; apply: boolean }) =>
    call<{ applied: boolean; changes: string[]; warnings: string[] }>('POST', '/import/stock', p),
  sensors: () => call<{ sensors: SensorView[]; bus: SensorBus; altitude_m: number }>('GET', '/sensors'),
  patchSensor: (id: string, p: SensorPatch) => call<SensorView>('PATCH', `/sensors/${encodeURIComponent(id)}`, p),
  deleteSensor: (id: string) => call('DELETE', `/sensors/${encodeURIComponent(id)}`),
  groups: () => call<Group[]>('GET', '/groups'),
  putGroups: (g: GroupIn[]) => call<Group[]>('PUT', '/groups', g),
  groupAction: (id: string, action: 'on' | 'off' | 'cycle') => call<Accepted>('POST', `/groups/${encodeURIComponent(id)}/actions`, { action }),
  users: () => call<User[]>('GET', '/users'),
  addUser: (u: Omit<User, 'mfa'> & { password: string }) => call<User>('POST', '/users', u),
  patchUser: (name: string, p: { role?: Role; outlets?: number[] | null; password?: string; current_password?: string }) =>
    call('PATCH', `/users/${encodeURIComponent(name)}`, p),
  deleteUser: (name: string) => call('DELETE', `/users/${encodeURIComponent(name)}`),
  tokens: () => call<Token[]>('GET', '/tokens'),
  addToken: (t: { name: string; role: Role; outlets: number[] | null }) => call<{ token: Token; secret: string }>('POST', '/tokens', t),
  deleteToken: (id: string) => call('DELETE', `/tokens/${id}`),
};
