import { ChangeDetectionStrategy, Component, computed, effect, inject, signal } from '@angular/core';
import { Router } from '@angular/router';
import { Api, Person } from '../api';
import { HandleComplete } from '../handle-complete';

/** Who the active account follows, and following someone new. */
@Component({
  imports: [HandleComplete],
  changeDetection: ChangeDetectionStrategy.OnPush,
  template: `
    <h1>Following</h1>
    <form (submit)="$event.preventDefault(); follow()">
      <label for="who">Follow an account</label>
      <div class="inline">
        <span class="grow">
          <input id="who" type="text" appHandles="whole" placeholder="user@example.social" [value]="who()" (input)="who.set($any($event.target).value)" />
        </span>
        <button type="submit" class="primary" [disabled]="busy() || !who().trim()">Follow</button>
      </div>
    </form>
    @if (error()) {
      <p class="error" role="alert">{{ error() }}</p>
    }
    @if (list(); as people) {
      @for (p of people; track p.uri) {
        <div class="card row">
          <a class="author" [href]="p.url" target="_blank" rel="noopener noreferrer">
            @if (p.avatar) {
              <img class="face" [src]="p.avatar" alt="" width="40" height="40" loading="lazy" />
            }
            <span>
              <strong>{{ p.name }}</strong> <span class="muted small handle">&#64;{{ p.acct }}</span>
              @if (p.state === 'pending') {
                <span class="muted small">· waiting for their server</span>
              }
            </span>
          </a>
          <button type="button" (click)="unfollow(p)" [attr.aria-label]="'Unfollow ' + p.name">Unfollow</button>
        </div>
      } @empty {
        <p class="muted">Not following anyone yet.</p>
      }
    } @else if (!error()) {
      <p class="muted">Loading…</p>
    }
  `,
})
export class FollowingPage {
  private readonly api = inject(Api);
  protected readonly list = signal<Person[] | null>(null);
  protected readonly who = signal('');
  protected readonly busy = signal(false);
  protected readonly error = signal('');
  private readonly me = computed(() => this.api.me()?.id ?? '');

  constructor() {
    const router = inject(Router);
    effect(() => {
      if (!this.me()) return void router.navigate(['/sign-in']);
      this.list.set(null);
      this.load();
    });
  }

  private load(): void {
    this.api.following().then(
      (list) => this.list.set(list),
      (e: Error) => this.error.set(e.message),
    );
  }

  protected async follow(): Promise<void> {
    this.busy.set(true);
    this.error.set('');
    try {
      await this.api.follow(this.who().trim());
      this.who.set('');
      this.load();
    } catch (e) {
      this.error.set((e as Error).message);
    } finally {
      this.busy.set(false);
    }
  }

  protected async unfollow(p: Person): Promise<void> {
    this.error.set('');
    try {
      await this.api.unfollow(p.uri);
      this.list.update((list) => (list ?? []).filter((x) => x.uri !== p.uri));
    } catch (e) {
      this.error.set((e as Error).message);
    }
  }
}
