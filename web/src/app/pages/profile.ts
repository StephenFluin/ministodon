import { ChangeDetectionStrategy, Component, effect, inject, input, signal } from '@angular/core';
import { Account, Api, Status } from '../api';
import { StatusCard } from '../status-card';
import { Interact } from '../interact';
import { mediaSrc } from '../media';

@Component({
  imports: [StatusCard],
  changeDetection: ChangeDetectionStrategy.OnPush,
  template: `
    @if (error()) {
      <p class="error" role="alert">{{ error() }}</p>
    } @else if (account(); as a) {
      @if (a.header) {
        <img class="header-image" [src]="src(a.header)" alt="" />
      }
      <div class="profile-head">
        @if (a.avatar) {
          <img class="avatar" [src]="src(a.avatar)" alt="" width="72" height="72" />
        }
        <h1>
          {{ a.display_name }}
          <small class="muted">&#64;{{ a.username }}&#64;{{ domain(a) }}</small>
        </h1>
        @if (!api.me()) {
          <button type="button" class="primary" aria-haspopup="dialog" (click)="interact.wanted.set({ kind: 'follow', uri: a.uri, name: a.display_name })">Follow</button>
        }
      </div>
      @if (a.note) {
        <div class="content" [innerHTML]="a.note"></div>
      }
      @if (a.fields.length) {
        <dl class="fields">
          @for (f of a.fields; track f.name) {
            <dt>{{ f.name }}</dt>
            <dd [innerHTML]="f.value"></dd>
          }
        </dl>
      }
      <p class="muted">{{ a.statuses_count }} {{ a.statuses_count === 1 ? 'post' : 'posts' }} · {{ a.followers_count }} {{ a.followers_count === 1 ? 'follower' : 'followers' }}</p>
      @for (s of posts(); track s.id) {
        <app-status-card [status]="s" />
      } @empty {
        <p class="muted">Nothing posted yet.</p>
      }
      @if (more()) {
        <button type="button" (click)="loadMore()" [disabled]="loading()">{{ loading() ? 'Loading…' : 'Older posts' }}</button>
      }
    } @else {
      <p class="muted">Loading…</p>
    }
  `,
})
export class ProfilePage {
  protected readonly src = mediaSrc;
  protected readonly api = inject(Api);
  protected readonly interact = inject(Interact);
  protected readonly host = location.host;
  /** The account's own domain, which is what its handle uses wherever the page is opened from. */
  protected domain(a: Account): string {
    return new URL(a.url).host;
  }
  readonly user = input.required<string>();

  protected readonly account = signal<Account | null>(null);
  protected readonly posts = signal<Status[]>([]);
  protected readonly more = signal(false);
  protected readonly loading = signal(false);
  protected readonly error = signal('');

  constructor() {
    effect(() => {
      const username = this.user();
      this.account.set(null);
      this.posts.set([]);
      this.error.set('');
      this.api
        .lookup(username)
        .then((account) => {
          this.account.set(account);
          document.title = `${account.display_name} (@${account.username}@${this.domain(account)})`;
          return this.loadMore();
        })
        .catch((e: Error) => this.error.set(e.message === 'Record not found' ? `There is no account named ${username} here.` : e.message));
    });
  }

  protected async loadMore(): Promise<void> {
    const account = this.account();
    if (!account) return;
    this.loading.set(true);
    try {
      const page = await this.api.statuses(account.id, this.posts().at(-1)?.id);
      this.posts.update((have) => [...have, ...page]);
      this.more.set(page.length === 20);
    } catch (e) {
      this.error.set((e as Error).message);
    } finally {
      this.loading.set(false);
    }
  }
}
