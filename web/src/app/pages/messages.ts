import { DatePipe } from '@angular/common';
import { ChangeDetectionStrategy, Component, computed, effect, inject, signal } from '@angular/core';
import { Router, RouterLink } from '@angular/router';
import { Api, Conversation } from '../api';
import { HandleComplete } from '../handle-complete';

/** Direct messages: conversations, and starting a new one. */
@Component({
  imports: [RouterLink, DatePipe, HandleComplete],
  changeDetection: ChangeDetectionStrategy.OnPush,
  template: `
    <h1>Messages</h1>
    <form (submit)="$event.preventDefault(); send()">
      <label for="to">To</label>
      <input id="to" type="text" appHandles="whole" placeholder="user@example.social" [value]="to()" (input)="to.set($any($event.target).value)" />
      <label for="text">Message</label>
      <textarea id="text" rows="3" [value]="text()" (input)="text.set($any($event.target).value)"></textarea>
      @if (error()) {
        <p class="error" role="alert">{{ error() }}</p>
      }
      <button type="submit" class="primary" [disabled]="busy() || !to().trim() || !text().trim()">{{ busy() ? 'Sending…' : 'Send' }}</button>
    </form>
    @if (list(); as conversations) {
      @for (c of conversations; track c.with.uri) {
        <a class="card row" routerLink="/messages/with" [queryParams]="{ who: c.with.uri }">
          <span class="author">
            @if (c.with.avatar) {
              <img class="face" [src]="c.with.avatar" alt="" width="40" height="40" loading="lazy" />
            }
            <span>
              <strong>{{ c.with.name }}</strong> <span class="muted small handle">&#64;{{ c.with.acct }}</span>
            </span>
          </span>
          <span class="muted small">{{ c.count }} · {{ c.last_at | date: 'MMM d, h:mm a' }}</span>
        </a>
      } @empty {
        <p class="muted">No messages yet.</p>
      }
    }
  `,
})
export class MessagesPage {
  private readonly api = inject(Api);
  private readonly router = inject(Router);
  protected readonly list = signal<Conversation[] | null>(null);
  protected readonly to = signal('');
  protected readonly text = signal('');
  protected readonly busy = signal(false);
  protected readonly error = signal('');
  private readonly me = computed(() => this.api.me()?.id ?? '');

  constructor() {
    effect(() => {
      if (!this.me()) return void this.router.navigate(['/sign-in']);
      this.list.set(null);
      this.api.conversations().then(
        (list) => this.list.set(list),
        (e: Error) => this.error.set(e.message),
      );
    });
  }

  protected async send(): Promise<void> {
    this.busy.set(true);
    this.error.set('');
    try {
      const to = this.to().trim();
      await this.api.sendMessage(to, this.text());
      const found = (await this.api.conversations()).find((c) => c.with.acct.toLowerCase() === to.replace(/^@/, '').toLowerCase() || c.with.uri === to);
      this.text.set('');
      this.to.set('');
      if (found) await this.router.navigate(['/messages/with'], { queryParams: { who: found.with.uri } });
      else this.list.set(await this.api.conversations());
    } catch (e) {
      this.error.set(`The message was not sent: ${(e as Error).message}`);
    } finally {
      this.busy.set(false);
    }
  }
}
