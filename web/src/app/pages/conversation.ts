import { DatePipe } from '@angular/common';
import { ChangeDetectionStrategy, Component, computed, effect, inject, input, signal } from '@angular/core';
import { Router, RouterLink } from '@angular/router';
import { Api, Message, Person } from '../api';

/** One conversation, oldest message first, with a box to answer. */
@Component({
  imports: [RouterLink, DatePipe],
  changeDetection: ChangeDetectionStrategy.OnPush,
  template: `
    <p><a routerLink="/messages">All messages</a></p>
    @if (other(); as them) {
      <h1>
        {{ them.name }}
        <small class="muted">&#64;{{ them.acct }}</small>
      </h1>
      @for (m of items(); track m.id) {
        <article class="card message" [class.mine]="m.mine">
          <div class="content" [innerHTML]="m.content"></div>
          @for (a of m.attachments; track a.url) {
            <a [href]="a.url" target="_blank" rel="noopener"><img class="attached" [src]="a.url" [alt]="a.description" loading="lazy" /></a>
          }
          <p class="muted small">{{ m.mine ? 'You' : them.name }} · {{ m.created_at | date: 'MMM d, h:mm a' }}</p>
        </article>
      }
      <form (submit)="$event.preventDefault(); send()">
        <label for="reply">Reply</label>
        <textarea id="reply" rows="3" [value]="text()" (input)="text.set($any($event.target).value)"></textarea>
        @if (error()) {
          <p class="error" role="alert">{{ error() }}</p>
        }
        <button type="submit" class="primary" [disabled]="busy() || !text().trim()">{{ busy() ? 'Sending…' : 'Send' }}</button>
      </form>
    } @else if (error()) {
      <p class="error" role="alert">{{ error() }}</p>
    } @else {
      <p class="muted">Loading…</p>
    }
  `,
})
export class ConversationPage {
  private readonly api = inject(Api);
  /** The other account's address, from the `who` query parameter. */
  readonly who = input('');
  protected readonly other = signal<Person | null>(null);
  protected readonly items = signal<Message[]>([]);
  protected readonly text = signal('');
  protected readonly busy = signal(false);
  protected readonly error = signal('');
  private readonly me = computed(() => this.api.me()?.id ?? '');

  constructor() {
    const router = inject(Router);
    let first = '';
    effect(() => {
      const me = this.me();
      if (!me) return void router.navigate(['/sign-in']);
      // A conversation belongs to one account: after switching, go back to the list.
      if (first && first !== me) return void router.navigate(['/messages']);
      first = me;
      this.api.conversation(this.who()).then(
        (c) => (this.other.set(c.with), this.items.set(c.items)),
        (e: Error) => this.error.set(e.message),
      );
    });
  }

  protected async send(): Promise<void> {
    const them = this.other();
    if (!them) return;
    this.busy.set(true);
    this.error.set('');
    try {
      const sent = await this.api.sendMessage(them.uri, this.text());
      this.items.update((list) => [...list, sent]);
      this.text.set('');
    } catch (e) {
      this.error.set(`The message was not sent: ${(e as Error).message}`);
    } finally {
      this.busy.set(false);
    }
  }
}
