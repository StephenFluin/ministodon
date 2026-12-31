import { DatePipe } from '@angular/common';
import { ChangeDetectionStrategy, Component, computed, effect, inject, signal, untracked } from '@angular/core';
import { Router, RouterLink } from '@angular/router';
import { Api, Notice, Person, Status } from '../api';
import { RemotePostCard } from '../remote-post';
import { StatusCard } from '../status-card';

/** One entry: a notice, or a run of likes or boosts of the same post, or of new followers. */
interface Group {
  first: Notice;
  people: Person[];
  unread: boolean;
}

const DID: Record<Notice['kind'], string> = {
  reply: 'replied to',
  mention: 'mentioned you',
  like: 'liked',
  boost: 'boosted',
  follow: 'followed you',
};

/** What happened to the active account. Opening the page marks it all as seen. */
@Component({
  imports: [DatePipe, RouterLink, RemotePostCard, StatusCard],
  changeDetection: ChangeDetectionStrategy.OnPush,
  template: `
    <h1>Notifications</h1>
    @if (error()) {
      <p class="error" role="alert">{{ error() }}</p>
    }
    @if (notices()) {
      @for (g of groups(); track g.first.id) {
        <section class="notice" [class.unread]="g.unread">
          @if (!g.first.post && !g.first.status) {
            <div class="faces">
              @for (p of g.people.slice(0, 8); track p.uri) {
                @if (p.avatar) {
                  <img class="face" [src]="p.avatar" alt="" width="32" height="32" loading="lazy" />
                }
              }
            </div>
          }
          <p>
            @for (p of g.people.slice(0, 3); track p.uri; let i = $index, last = $last) {
              {{ i === 0 ? '' : last && g.people.length <= 3 ? ' and ' : ', ' }}<a [href]="p.url" target="_blank" rel="noopener noreferrer" [title]="'@' + p.acct"><strong>{{ p.name }}</strong></a>
            }
            @if (g.people.length > 3) {
              and {{ g.people.length - 3 }} more
            }
            {{ did[g.first.kind] }}
            @if (g.first.yours; as y) {
              <a [routerLink]="['/@' + y.account.username, y.id]">your post</a>&ngsp;
            }
            <time class="muted small" [attr.datetime]="g.first.at">· {{ g.first.at | date: 'MMM d, h:mm a' }}</time>
          </p>
          @if (g.first.post; as post) {
            <app-remote-post [post]="post" />
          } @else if (g.first.status) {
            <app-status-card [status]="g.first.status" />
          } @else if (g.first.yours; as y) {
            <a class="excerpt" [routerLink]="['/@' + y.account.username, y.id]">{{ text(y) }}</a>
          }
        </section>
      } @empty {
        <p class="muted">Nothing here yet.</p>
      }
      @if (next()) {
        <button type="button" (click)="older()" [disabled]="loading()">{{ loading() ? 'Loading…' : 'Older notifications' }}</button>
      }
    } @else if (!error()) {
      <p class="muted">Loading…</p>
    }
  `,
})
export class NotificationsPage {
  protected readonly api = inject(Api);
  protected readonly did = DID;
  protected readonly notices = signal<Notice[] | null>(null);
  protected readonly next = signal<string | null>(null);
  protected readonly loading = signal(false);
  protected readonly error = signal('');
  /** What had been seen before this page was opened. */
  private readonly seen = signal(0);
  private readonly who = computed(() => this.api.me()?.id ?? '');
  private loadedFor = '';

  protected readonly groups = computed(() => {
    const groups: Group[] = [];
    for (const n of this.notices() ?? []) {
      const last = groups.at(-1);
      const unread = n.id > this.seen();
      const joins = last && !n.post && !n.status && last.first.kind === n.kind && last.first.yours?.id === n.yours?.id && last.unread === unread;
      if (joins) last.people.push(n.who);
      else groups.push({ first: n, people: [n.who], unread });
    }
    return groups;
  });

  constructor() {
    const router = inject(Router);
    // Runs for a new active account, and when something new arrives while the page is open.
    effect(() => {
      const who = this.who();
      const unread = this.api.unread();
      if (!who) return void router.navigate(['/sign-in']);
      if (this.loadedFor === who && !unread) return;
      untracked(() => this.load(who));
    });
  }

  private async load(who: string): Promise<void> {
    const again = this.loadedFor === who;
    this.loadedFor = who;
    this.error.set('');
    if (!again) this.notices.set(null);
    try {
      const page = await this.api.notices();
      if (this.who() !== who) return;
      if (!again) this.seen.set(page.seen);
      this.notices.set(page.items);
      this.next.set(page.next);
      if (page.latest > page.seen) await this.api.seen(page.latest);
      if (this.who() === who) this.api.unread.set(0);
    } catch (e) {
      if (this.who() === who) this.error.set((e as Error).message);
    }
  }

  protected async older(): Promise<void> {
    const [from, who] = [this.next(), this.who()];
    if (!from || this.loading()) return;
    this.loading.set(true);
    try {
      const page = await this.api.notices(from);
      if (this.who() !== who) return;
      this.notices.update((have) => [...(have ?? []), ...page.items]);
      this.next.set(page.next);
    } catch (e) {
      this.error.set((e as Error).message);
    } finally {
      this.loading.set(false);
    }
  }

  protected text(status: Status): string {
    return new DOMParser().parseFromString(status.content, 'text/html').body.textContent?.trim() || 'Your post';
  }
}
