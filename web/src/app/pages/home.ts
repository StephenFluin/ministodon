import { ChangeDetectionStrategy, Component, computed, effect, inject, signal } from '@angular/core';
import { RouterLink } from '@angular/router';
import { Account, Api, RemotePost } from '../api';
import { RemotePostCard } from '../remote-post';

/** Signed in: the active account's feed. Otherwise: the accounts on this server. */
@Component({
  imports: [RouterLink, RemotePostCard],
  changeDetection: ChangeDetectionStrategy.OnPush,
  template: `
    @if (error()) {
      <p class="error" role="alert">{{ error() }}</p>
    }
    @if (api.me()) {
      <div class="heading">
        <h1>Feed</h1>
        <a routerLink="/following">Following</a>
      </div>
      @if (posts(); as list) {
        @for (p of list; track p.id) {
          <app-remote-post [post]="p" />
        } @empty {
          <p class="muted">Nothing here yet.</p>
        }
        @if (next()) {
          <button type="button" (click)="older()" [disabled]="loading()">{{ loading() ? 'Loading…' : 'Older posts' }}</button>
        }
      } @else if (!error()) {
        <p class="muted">Loading…</p>
      }
    } @else {
      <h1>Accounts on this server</h1>
      @if (accounts(); as list) {
        @for (a of list; track a.id) {
          <a class="card row" [routerLink]="['/@' + a.username]">
            <span>
              <strong>{{ a.display_name }}</strong> <span class="muted">&#64;{{ a.acct }}&#64;{{ domainOf(a.url) }}</span>
            </span>
            <span class="muted small">{{ a.statuses_count }} {{ a.statuses_count === 1 ? 'post' : 'posts' }} · {{ a.followers_count }} {{ a.followers_count === 1 ? 'follower' : 'followers' }}</span>
          </a>
        } @empty {
          <p class="muted">No accounts yet.</p>
        }
      } @else if (!error()) {
        <p class="muted">Loading…</p>
      }
    }
  `,
})
export class HomePage {
  protected readonly api = inject(Api);
  protected domainOf(url: string): string {
    return new URL(url).host;
  }
  protected readonly accounts = signal<Account[] | null>(null);
  protected readonly posts = signal<RemotePost[] | null>(null);
  protected readonly next = signal<string | null>(null);
  protected readonly loading = signal(false);
  protected readonly error = signal('');
  private readonly who = computed(() => this.api.me()?.id ?? '');

  constructor() {
    // Runs again when the active account changes, so the feed is always that account's.
    effect(() => {
      const who = this.who();
      this.error.set('');
      this.posts.set(null);
      this.next.set(null);
      if (who) {
        this.api.feed().then(
          (page) => this.who() === who && (this.posts.set(page.items), this.next.set(page.next)),
          (e: Error) => this.error.set(e.message),
        );
      } else {
        this.api.directory().then(
          (list) => this.accounts.set(list),
          (e: Error) => this.error.set(e.message),
        );
      }
    });
  }

  protected async older(): Promise<void> {
    const from = this.next();
    if (!from || this.loading()) return;
    this.loading.set(true);
    try {
      const page = await this.api.feed(from);
      this.posts.update((have) => [...(have ?? []), ...page.items]);
      this.next.set(page.next);
    } catch (e) {
      this.error.set((e as Error).message);
    } finally {
      this.loading.set(false);
    }
  }
}
