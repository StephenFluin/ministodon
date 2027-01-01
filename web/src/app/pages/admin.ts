import { ChangeDetectionStrategy, Component, inject, signal } from '@angular/core';
import { Router } from '@angular/router';
import { DatePipe } from '@angular/common';
import { AdminAccount, AdminOverview, Api, ApiError, FailingServer } from '../api';

/** What the command line does, for admin accounts: accounts, sign-in, tokens, followers, deliveries. */
@Component({
  imports: [DatePipe],
  changeDetection: ChangeDetectionStrategy.OnPush,
  template: `
    <h1>Admin</h1>
    @if (error()) {
      <p class="error" role="alert">{{ error() }}</p>
    }
    @if (notice()) {
      <p role="status">{{ notice() }}</p>
    }
    @if (newToken(); as t) {
      <div class="card" role="status">
        <p><strong>Token "{{ t.label }}" for &#64;{{ t.username }}.</strong> Copy it now; it cannot be shown again.</p>
        <p><code class="secret">{{ t.token }}</code></p>
        <button type="button" (click)="copy(t.token)">Copy</button>
        <button type="button" (click)="newToken.set(null)">Done</button>
      </div>
    }
    @if (data(); as d) {
      <p class="muted small">
        Ministodon {{ d.version }} on {{ d.domain }}. Google sign-in is {{ d.google ? 'on' : 'not set up' }}.
        @if (!d.delivery) {
          <strong>Delivery is off: posts are queued, not sent.</strong>
        }
      </p>

      <h2>Accounts</h2>
      @for (a of d.accounts; track a.id) {
        <section class="card">
          <header>
            <span>
              <strong>{{ a.name }}</strong> <span class="muted">&#64;{{ a.username }}</span>
              @if (a.admin) {
                <span class="tag">admin</span>
              }
            </span>
            <span class="muted small">{{ a.posts }} posts · {{ a.followers }} followers</span>
          </header>
          <p class="small">
            Password: {{ a.has_password ? 'set' : 'none' }} ·
            {{ a.web_sessions }} {{ a.web_sessions === 1 ? 'browser' : 'browsers' }} signed in
          </p>
          <details (toggle)="$any($event.target).open && loadFollowers(a)">
            <summary>Manage &#64;{{ a.username }}</summary>

            <h3>Google accounts that can sign in</h3>
            @for (e of a.emails; track e) {
              <p class="line">
                <span>{{ e }}</span>
                <button type="button" class="link" (click)="run('remove_email', a, { email: e }, 'Removed ' + e)">Remove</button>
              </p>
            } @empty {
              <p class="muted small">None.</p>
            }
            <form class="inline" (submit)="$event.preventDefault(); run('add_email', a, { email: email.value }, 'Linked ' + email.value, email)">
              <label [for]="'email' + a.id">Google account email</label>
              <input [id]="'email' + a.id" #email type="email" autocomplete="off" required />
              <button type="submit">Link</button>
            </form>

            <h3>Password</h3>
            <form class="inline" (submit)="$event.preventDefault(); run('set_password', a, { password: pw.value }, 'Password set for @' + a.username, pw)">
              <label [for]="'pw' + a.id">New password (at least 10 characters)</label>
              <input [id]="'pw' + a.id" #pw type="password" autocomplete="new-password" minlength="10" required />
              <button type="submit">Set password</button>
            </form>
            <p><button type="button" (click)="run('sign_out_everywhere', a, {}, 'Signed @' + a.username + ' out of every browser')">Sign out of every browser</button></p>

            <h3>Access tokens for tools</h3>
            @for (t of a.tokens; track t.label) {
              <p class="line">
                <span>{{ t.label }} <span class="muted small">since {{ t.created_at.slice(0, 10) }}</span></span>
                <button type="button" class="link" (click)="run('revoke_token', a, { label: t.label }, 'Revoked ' + t.label)">Revoke</button>
              </p>
            } @empty {
              <p class="muted small">None.</p>
            }
            <form class="inline" (submit)="$event.preventDefault(); createToken(a, label)">
              <label [for]="'label' + a.id">Name for a new token</label>
              <input [id]="'label' + a.id" #label type="text" maxlength="60" autocomplete="off" required />
              <button type="submit">Create token</button>
            </form>

            <h3>Admin</h3>
            <button type="button" (click)="run('set_admin', a, { admin: !a.admin }, a.admin ? 'Removed admin from @' + a.username : 'Made @' + a.username + ' an admin')">
              {{ a.admin ? 'Remove admin' : 'Make admin' }}
            </button>

            <h3>Followers</h3>
            @if (followers()[a.id]; as list) {
              @for (f of list; track f.uri) {
                <p class="line small"><a [href]="f.uri" rel="noopener noreferrer">{{ f.uri }}</a> <span class="muted">{{ f.since.slice(0, 10) }}</span></p>
              } @empty {
                <p class="muted small">None yet.</p>
              }
            } @else {
              <p class="muted small">Loading…</p>
            }
          </details>
        </section>
      }

      <h2>New account</h2>
      <form (submit)="$event.preventDefault(); createAccount(username, name)">
        <label for="new-username">Username (letters, digits, underscores)</label>
        <input id="new-username" #username type="text" maxlength="30" pattern="[A-Za-z0-9_]+" autocapitalize="none" spellcheck="false" required />
        <label for="new-name">Display name</label>
        <input id="new-name" #name type="text" maxlength="100" />
        <button type="submit" [disabled]="busy()">Create account</button>
      </form>

      <h2>Link previews</h2>
      @for (site of d.preview_sites; track site) {
        <p class="line">
          <span>{{ site }}</span>
          <button type="button" class="link" [attr.aria-label]="'Remove ' + site" [disabled]="busy()" (click)="run('remove_preview_site', null, { site }, 'Removed ' + site)">Remove</button>
        </p>
      } @empty {
        <p class="muted small">None.</p>
      }
      <form class="inline" (submit)="$event.preventDefault(); run('add_preview_site', null, { site: site.value }, 'Added ' + site.value, site)">
        <label for="preview-site">Site</label>
        <input id="preview-site" #site type="text" inputmode="url" autocapitalize="none" autocomplete="off" spellcheck="false" placeholder="example.com" required />
        <button type="submit" [disabled]="busy()">Add</button>
      </form>

      <h2>Deliveries</h2>
      <p>{{ d.queue.waiting }} waiting to be sent.</p>
      @for (q of d.queue.servers; track q.host) {
        <section class="card">
          <header>
            <span>
              <strong>{{ q.host }}</strong>
              <span class="muted small"> · {{ q.followers }} {{ q.followers === 1 ? 'follower' : 'followers' }} there</span>
            </span>
            <button type="button" [disabled]="busy()" (click)="forget(q)">Forget this server</button>
          </header>
          <p>
            {{ q.reason }}
            @if (q.failing_since) {
              No answer since {{ q.failing_since | date: 'MMM d, h:mm a' }}.
            }
            @if (q.paused) {
              <strong>New posts are not sent there until it is heard from again.</strong>
            }
          </p>
          <p class="small">
            @if (q.waiting) {
              {{ q.what }} waiting@if (q.since) { since {{ q.since | date: 'MMM d, h:mm a' }}}.
              Tried {{ q.attempts }} of {{ q.max_attempts }} times@if (q.next_try) {, next try {{ q.next_try | date: 'MMM d, h:mm a' }}}.
            }
            @if (q.gave_up) {
              Gave up on {{ q.gave_up }} in the last week.
            }
          </p>
          <p class="muted small">{{ q.detail }}</p>
        </section>
      } @empty {
        <p class="muted small">No failing deliveries.</p>
      }
    }
  `,
})
export class AdminPage {
  private readonly api = inject(Api);
  private readonly router = inject(Router);
  protected readonly data = signal<AdminOverview | null>(null);
  protected readonly followers = signal<Record<string, { uri: string; since: string }[]>>({});
  protected readonly error = signal('');
  protected readonly notice = signal('');
  protected readonly busy = signal(false);
  protected readonly newToken = signal<{ username: string; label: string; token: string } | null>(null);

  constructor() {
    if (!this.api.me()) this.router.navigate(['/sign-in']);
    else this.reload();
  }

  private async reload(): Promise<void> {
    try {
      this.data.set(await this.api.adminOverview());
    } catch (e) {
      this.data.set(null);
      this.error.set(e instanceof ApiError && e.status === 403 ? 'This page is for admin accounts. Switch to one in the menu above.' : (e as Error).message);
    }
  }

  /** One change, then a fresh copy of everything so the page shows what the server now has. */
  protected async run(action: string, account: AdminAccount | null, fields: Record<string, unknown>, done: string, clear?: HTMLInputElement): Promise<unknown> {
    this.busy.set(true);
    this.error.set('');
    this.notice.set('');
    try {
      const result = await this.api.adminAction(action, { ...fields, ...(account ? { account: account.id } : {}) });
      if (clear) clear.value = '';
      this.notice.set(done + '.');
      await this.reload();
      return result;
    } catch (e) {
      this.error.set((e as Error).message);
      return null;
    } finally {
      this.busy.set(false);
    }
  }

  protected async forget(q: FailingServer): Promise<void> {
    const people = q.followers === 1 ? '1 follower' : `${q.followers} followers`;
    if (!confirm(`Stop sending to ${q.host} and remove ${people} on it?`)) return;
    await this.run('forget_server', null, { host: q.host }, `Stopped sending to ${q.host}`);
  }

  protected async createToken(account: AdminAccount, label: HTMLInputElement): Promise<void> {
    const name = label.value;
    const result = (await this.run('create_token', account, { label: name }, 'Token created', label)) as { token: string } | null;
    if (result) this.newToken.set({ username: account.username, label: name, token: result.token });
  }

  protected async createAccount(username: HTMLInputElement, name: HTMLInputElement): Promise<void> {
    const created = username.value;
    if (await this.run('create_account', null, { username: created, name: name.value }, 'Created @' + created + '. Set a password or link a Google account so it can sign in', username)) {
      name.value = '';
    }
  }

  protected async loadFollowers(account: AdminAccount): Promise<void> {
    if (this.followers()[account.id]) return;
    try {
      const list = await this.api.adminFollowers(account.id);
      this.followers.update((f) => ({ ...f, [account.id]: list }));
    } catch (e) {
      this.error.set((e as Error).message);
    }
  }

  protected copy(text: string): void {
    navigator.clipboard.writeText(text).then(() => this.notice.set('Copied.'), () => this.error.set('Could not copy; select the token and copy it by hand.'));
  }
}
