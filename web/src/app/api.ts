import { Injectable, signal } from '@angular/core';

export interface Account {
  id: string;
  username: string;
  acct: string;
  display_name: string;
  url: string;
  followers_count: number;
  statuses_count: number;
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

export interface Status {
  id: string;
  created_at: string;
  in_reply_to_id: string | null;
  url: string;
  content: string;
  replies_count: number;
  reblogs_count: number;
  favourites_count: number;
  account: Account;
  media_attachments: Media[];
  poll: Poll | null;
}

export interface NewPoll {
  options: string[];
  expires_in: number;
  multiple: boolean;
}

const TOKEN_KEY = 'ministodon.token';

/** Talks to the server's Mastodon-shaped API. The access token lives in this browser only. */
@Injectable({ providedIn: 'root' })
export class Api {
  readonly token = signal(localStorage.getItem(TOKEN_KEY) ?? '');
  /** The signed-in account, once the token has been checked. */
  readonly me = signal<Account | null>(null);

  constructor() {
    if (this.token()) this.checkToken().catch(() => undefined);
  }

  private async call<T>(path: string, init: RequestInit = {}): Promise<T> {
    const headers = new Headers(init.headers);
    if (this.token()) headers.set('authorization', `Bearer ${this.token()}`);
    const res = await fetch(path, { ...init, headers });
    const body = await res.json().catch(() => ({}));
    if (!res.ok) throw new Error(body.error ?? `The server answered ${res.status}`);
    return body as T;
  }

  /** Saves a token if the server accepts it; throws with the server's reason if not. */
  async signIn(token: string): Promise<void> {
    this.token.set(token.trim());
    try {
      await this.checkToken();
      localStorage.setItem(TOKEN_KEY, this.token());
    } catch (e) {
      this.signOut();
      throw e;
    }
  }

  signOut(): void {
    localStorage.removeItem(TOKEN_KEY);
    this.token.set('');
    this.me.set(null);
  }

  private async checkToken(): Promise<void> {
    this.me.set(await this.call<Account>('/api/v1/accounts/verify_credentials'));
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
  context(id: string): Promise<{ ancestors: Status[]; descendants: Status[] }> {
    return this.call(`/api/v1/statuses/${id}/context`);
  }

  async upload(file: File, description: string): Promise<Media> {
    const form = new FormData();
    form.set('file', file);
    form.set('description', description);
    return this.call('/api/v2/media', { method: 'POST', body: form });
  }

  post(status: string, opts: { mediaIds?: string[]; replyTo?: string; poll?: NewPoll } = {}): Promise<Status> {
    return this.call('/api/v1/statuses', {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ status, media_ids: opts.mediaIds ?? [], in_reply_to_id: opts.replyTo, poll: opts.poll, visibility: 'public' }),
    });
  }
}
