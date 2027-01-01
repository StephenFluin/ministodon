import { Injectable, computed, signal } from '@angular/core';

export class ApiError extends Error {
  constructor(
    message: string,
    readonly status: number,
  ) {
    super(message);
  }
}

export interface Account {
  id: string;
  username: string;
  /** The address other servers know the account by. */
  uri: string;
  acct: string;
  display_name: string;
  url: string;
  followers_count: number;
  statuses_count: number;
  /** The bio, as HTML made by the server. */
  note: string;
  avatar: string;
  header: string;
  fields: { name: string; value: string }[];
  /** Only present for your own signed-in accounts. */
  admin?: boolean;
}

export interface AdminAccount {
  id: string;
  username: string;
  name: string;
  admin: boolean;
  has_password: boolean;
  followers: number;
  posts: number;
  emails: string[];
  tokens: { label: string; created_at: string }[];
  web_sessions: number;
}

/** A server that deliveries are failing to. */
export interface FailingServer {
  host: string;
  /** Still being retried, and given up on in the last week. */
  waiting: number;
  gave_up: number;
  attempts: number;
  max_attempts: number;
  /** When the oldest of them was queued. */
  since: string | null;
  next_try: string | null;
  /** What is waiting, e.g. "2 posts, 1 boost". */
  what: string;
  reason: string;
  /** The raw error. */
  detail: string;
  followers: number;
  /** Since when nothing sent there has been answered, if it is failing now. */
  failing_since: string | null;
  /** True once it has failed for a week: new posts are no longer sent there. */
  paused: boolean;
}

/** A follower on a server that has been silent for 30 days. */
export interface DeadFollower {
  account: Person;
  server: string;
  since: string;
}

export interface AdminOverview {
  version: string;
  domain: string;
  google: boolean;
  delivery: boolean;
  accounts: AdminAccount[];
  queue: { waiting: number; servers: FailingServer[] };
  /** Sites whose links show a preview. */
  preview_sites: string[];
}

export interface Media {
  id: string;
  type: string;
  url: string;
  description: string;
}

export interface Poll {
  expires_at: string;
  expired: boolean;
  multiple: boolean;
  votes_count: number;
  voters_count: number;
  options: { title: string; votes_count: number }[];
}

/** What a page a post links to says about itself. */
export interface LinkPreview {
  url: string;
  title: string;
  description: string;
  provider_name: string;
  image: string | null;
}

export interface Status {
  id: string;
  created_at: string;
  in_reply_to_id: string | null;
  uri: string;
  url: string;
  content: string;
  replies_count: number;
  reblogs_count: number;
  favourites_count: number;
  account: Account;
  media_attachments: Media[];
  poll: Poll | null;
  card: LinkPreview | null;
  /** The server would read the linked page if asked with `card()`. */
  card_waiting: boolean;
}

/** An account on any server, as the reading side shows it. */
export interface Person {
  uri: string;
  /** `user@domain`, or just the domain while the server has not learned the name yet. */
  acct: string;
  name: string;
  avatar: string;
  url: string;
  local: boolean;
  /** Only in the list of followed accounts: `pending` until their server accepts. */
  state?: string;
}

/** A post from another server. Its HTML was cleaned by our server. */
export interface RemotePost {
  id: string;
  uri: string;
  url: string;
  content: string;
  /** A content warning, when the author set one. */
  summary: string;
  created_at: string;
  account: Person;
  boosted_by: Person | null;
  /** Whether the active account has liked or boosted it. */
  liked?: boolean;
  boosted?: boolean;
  attachments: { url: string; type: string; description: string }[];
  card: LinkPreview | null;
  card_waiting: boolean;
}

/** What an address from another site turned out to be. */
export type Lookup =
  | { kind: 'post'; post: RemotePost }
  | { kind: 'account'; account: Person; following: string | null }
  | { kind: 'local'; path: string };

export type ThreadItem = { kind: 'local'; status: Status } | { kind: 'remote'; post: RemotePost } | { kind: 'link'; uri: string };

/** Something that happened to the active account. */
export interface Notice {
  id: number;
  kind: 'reply' | 'mention' | 'like' | 'boost' | 'follow';
  at: string;
  who: Person;
  /** The account's own post it is about. */
  yours: Status | null;
  /** The reply or mention: from another server, or from an account on this one. */
  post?: RemotePost;
  status?: Status | null;
}

/** The conversation around a post, each list in reading order. */
export interface Thread {
  above: ThreadItem[];
  below: ThreadItem[];
}

export interface Message {
  id: string;
  mine: boolean;
  content: string;
  created_at: string;
  attachments: { url: string; type: string; description: string }[];
}

export interface Conversation {
  with: Person;
  last_at: string;
  count: number;
}

export interface NewPoll {
  options: string[];
  expires_in: number;
  multiple: boolean;
}

interface Session {
  token: string;
  account: Account;
}

const SESSIONS_KEY = 'ministodon.sessions';
const ACTIVE_KEY = 'ministodon.active';

function stored(): Session[] {
  try {
    const list = JSON.parse(localStorage.getItem(SESSIONS_KEY) ?? '[]');
    return Array.isArray(list) ? list.filter((s) => s?.token && s?.account?.id) : [];
  } catch {
    return [];
  }
}

/**
 * Talks to the server's Mastodon-shaped API. Several accounts can be signed in at once in
 * this browser; one is active, and requests are made as that one.
 */
@Injectable({ providedIn: 'root' })
export class Api {
  private readonly sessions = signal<Session[]>(stored());
  private readonly activeId = signal(localStorage.getItem(ACTIVE_KEY) ?? '');

  /** Every account signed in on this browser. */
  readonly accounts = computed(() => this.sessions().map((s) => s.account));
  private readonly active = computed(() => this.sessions().find((s) => s.account.id === this.activeId()) ?? this.sessions()[0] ?? null);
  /** The account requests are made as, or null when nobody is signed in. */
  readonly me = computed(() => this.active()?.account ?? null);
  /** How many notifications the active account has not seen. */
  readonly unread = signal(0);

  constructor() {
    // Drop sign-ins the server no longer accepts (signed out elsewhere, or lapsed), and
    // refresh the counts shown for the rest.
    for (const session of this.sessions()) {
      this.call<Account>('/api/v1/accounts/verify_credentials', {}, session.token).then(
        (account) => this.save(this.sessions().map((s) => (s.token === session.token ? { ...s, account } : s))),
        (e: ApiError) => e.status === 401 && this.save(this.sessions().filter((s) => s.token !== session.token)),
      );
    }
  }

  private save(sessions: Session[], activeId = this.activeId()): void {
    this.sessions.set(sessions);
    this.activeId.set(sessions.some((s) => s.account.id === activeId) ? activeId : (sessions[0]?.account.id ?? ''));
    localStorage.setItem(SESSIONS_KEY, JSON.stringify(sessions));
    localStorage.setItem(ACTIVE_KEY, this.activeId());
  }

  private async call<T>(path: string, init: RequestInit = {}, token = this.active()?.token): Promise<T> {
    const headers = new Headers(init.headers);
    if (token) headers.set('authorization', `Bearer ${token}`);
    const res = await fetch(path, { ...init, headers });
    const body = await res.json().catch(() => ({}));
    if (!res.ok) throw new ApiError(body.error ?? `The server answered ${res.status}`, res.status);
    return body as T;
  }

  private json(body: unknown): RequestInit {
    return { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(body) };
  }

  /** Adds a signed-in account and makes it the active one. Signing in again replaces the old sign-in. */
  private add(token: string, account: Account): void {
    this.save([...this.sessions().filter((s) => s.account.id !== account.id), { token, account }], account.id);
  }

  async signIn(username: string, password: string): Promise<void> {
    const res = await this.call<{ access_token: string; account: Account }>('/api/ministodon/sign_in', this.json({ username, password }), '');
    this.add(res.access_token, res.account);
  }

  signInMethods(): Promise<{ password: boolean; google: boolean }> {
    return this.call('/api/ministodon/sign_in_methods', {}, '');
  }

  /** Finishes a Google sign-in: swaps the one-time code for a session per linked account. */
  async redeemGoogle(code: string): Promise<void> {
    const sessions = await this.call<{ access_token: string; account: Account }[]>('/api/ministodon/google/redeem', this.json({ code }), '');
    // Added last to first, so the first linked account ends up the active one.
    for (const s of [...sessions].reverse()) this.add(s.access_token, s.account);
  }

  adminOverview(): Promise<AdminOverview> {
    return this.call('/api/ministodon/admin/overview');
  }

  adminFollowers(accountId: string): Promise<{ uri: string; since: string }[]> {
    return this.call(`/api/ministodon/admin/followers?account=${encodeURIComponent(accountId)}`);
  }

  adminAction<T = unknown>(action: string, fields: Record<string, unknown> = {}): Promise<T> {
    return this.call('/api/ministodon/admin/action', this.json({ action, ...fields }));
  }

  /** For accounts without a password: an access token made on the server's command line. */
  async signInWithToken(token: string): Promise<void> {
    token = token.trim();
    this.add(token, await this.call<Account>('/api/v1/accounts/verify_credentials', {}, token));
  }

  switchTo(accountId: string): void {
    this.save(this.sessions(), accountId);
  }

  /** Signs the active account out of this browser. Other signed-in accounts stay. */
  async signOut(): Promise<void> {
    const session = this.active();
    if (!session) return;
    await this.call('/api/ministodon/sign_out', { method: 'POST' }, session.token).catch(() => undefined);
    this.save(this.sessions().filter((s) => s.token !== session.token));
  }

  changePassword(current: string, next: string): Promise<void> {
    return this.call('/api/ministodon/password', this.json({ current_password: current, new_password: next }));
  }

  directory(): Promise<Account[]> {
    return this.call('/api/v1/directory?local=true');
  }
  lookup(username: string): Promise<Account> {
    return this.call(`/api/v1/accounts/lookup?acct=${encodeURIComponent(username)}`);
  }
  statuses(accountId: string, olderThan?: string): Promise<Status[]> {
    return this.call(`/api/v1/accounts/${accountId}/statuses?limit=20${olderThan ? `&max_id=${olderThan}` : ''}`);
  }
  status(id: string): Promise<Status> {
    return this.call(`/api/v1/statuses/${id}`);
  }
  /** Has the server read the page a post links to. */
  card(uri: string): Promise<{ card: LinkPreview | null }> {
    return this.call(`/api/ministodon/card?uri=${encodeURIComponent(uri)}`);
  }
  /** What a post answers and the answers to it, from this server and others. */
  thread(uri: string): Promise<Thread> {
    return this.call(`/api/ministodon/thread?uri=${encodeURIComponent(uri)}`);
  }

  async upload(file: File, description: string): Promise<Media> {
    const form = new FormData();
    form.set('file', file);
    form.set('description', description);
    return this.call('/api/v2/media', { method: 'POST', body: form });
  }

  post(status: string, opts: { mediaIds?: string[]; replyTo?: string; poll?: NewPoll } = {}): Promise<Status> {
    return this.call('/api/v1/statuses', this.json({ status, media_ids: opts.mediaIds ?? [], in_reply_to_id: opts.replyTo, poll: opts.poll, visibility: 'public' }));
  }

  feed(olderThan?: string): Promise<{ items: RemotePost[]; next: string | null }> {
    return this.call('/api/ministodon/feed' + (olderThan ? `?max_id=${olderThan}` : ''));
  }
  notices(olderThan?: string): Promise<{ items: Notice[]; next: string | null; seen: number; latest: number }> {
    return this.call('/api/ministodon/notices' + (olderThan ? `?max_id=${olderThan}` : ''));
  }
  async seen(id: number): Promise<void> {
    await this.call('/api/ministodon/notices/seen', this.json({ id }));
  }
  async checkUnread(): Promise<void> {
    const who = this.me()?.id;
    const count = who ? (await this.call<{ count: number }>('/api/ministodon/notices/unread')).count : 0;
    if (this.me()?.id === who) this.unread.set(count);
  }
  following(): Promise<Person[]> {
    return this.call('/api/ministodon/following');
  }
  follow(account: string): Promise<Person> {
    return this.call('/api/ministodon/follow', this.json({ account }));
  }
  unfollow(uri: string): Promise<void> {
    return this.call('/api/ministodon/unfollow', this.json({ uri }));
  }
  conversations(): Promise<Conversation[]> {
    return this.call('/api/ministodon/conversations');
  }
  conversation(withUri: string): Promise<{ with: Person; items: Message[] }> {
    return this.call('/api/ministodon/conversation?with=' + encodeURIComponent(withUri));
  }
  sendMessage(to: string, text: string): Promise<Message> {
    return this.call('/api/ministodon/messages', this.json({ to, text }));
  }
  /** Accounts whose handle or name starts with what was typed. */
  handles(q: string): Promise<Person[]> {
    return this.call('/api/ministodon/handles?q=' + encodeURIComponent(q));
  }

  /** Where the active account's email about messages and replies goes; `available` is false when the server cannot send email. */
  notifications(): Promise<{ email: string; available: boolean }> {
    return this.call('/api/ministodon/notifications');
  }
  setNotificationEmail(email: string): Promise<void> {
    return this.call('/api/ministodon/notifications', this.json({ email }));
  }

  /** Opens a post or an account on another server by its address. */
  open(uri: string): Promise<Lookup> {
    return this.call('/api/ministodon/lookup?uri=' + encodeURIComponent(uri));
  }

  /** Where on a visitor's own server a post or an account opens: `{uri}` stands for its address. */
  interactionPage(server: string): Promise<{ server: string; template: string }> {
    return this.call('/api/ministodon/interact?server=' + encodeURIComponent(server));
  }

  /** Likes or boosts a post from another server, or takes that back. */
  react(uri: string, kind: 'like' | 'boost', on: boolean): Promise<void> {
    return this.call('/api/ministodon/react', this.json({ uri, kind, on }));
  }
  /** Replies in public to a post from another server. Answers the reply's page here. */
  reply(uri: string, text: string, mediaIds: string[] = []): Promise<{ path: string }> {
    return this.call('/api/ministodon/reply', this.json({ uri, text, media_ids: mediaIds }));
  }

  /** The active account's followers on servers that have been silent for 30 days. */
  deadFollowers(): Promise<DeadFollower[]> {
    return this.call('/api/ministodon/dead_followers');
  }
  removeDeadFollowers(): Promise<{ removed: number }> {
    return this.call('/api/ministodon/dead_followers', { method: 'POST' });
  }
}
