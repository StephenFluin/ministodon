import { afterNextRender, ChangeDetectionStrategy, Component, computed, effect, ElementRef, inject, Injector, input, signal, untracked, viewChild } from '@angular/core';
import { RouterLink } from '@angular/router';
import { Api, Status, Thread } from '../api';
import { StatusCard } from '../status-card';
import { keepInView, ThreadItems } from '../thread-items';

/** One of this server's posts, with the conversation around it. */
@Component({
  imports: [StatusCard, ThreadItems, RouterLink],
  changeDetection: ChangeDetectionStrategy.OnPush,
  template: `
    @if (error()) {
      <p class="error" role="alert">{{ error() }}</p>
    } @else if (status(); as s) {
      <app-thread-items [items]="thread().above" />
      <div #focus><app-status-card [status]="s" [focused]="true" /></div>
      @if (api.me()?.id === s.account.id) {
        <a class="button" routerLink="/compose" [queryParams]="{ reply: last() }">Add to this thread</a>
      }
      <app-thread-items [items]="thread().below" />
    } @else {
      <p class="muted">Loading…</p>
    }
  `,
})
export class PostPage {
  protected readonly api = inject(Api);
  private readonly injector = inject(Injector);
  readonly user = input.required<string>();
  readonly id = input.required<string>();

  protected readonly status = signal<Status | null>(null);
  protected readonly thread = signal<Thread>({ above: [], below: [] });
  protected readonly error = signal('');
  private readonly focus = viewChild<ElementRef<HTMLElement>>('focus');
  private readonly who = computed(() => this.api.me()?.id ?? '');

  /** The end of the author's own thread from this post on: what a further post answers. */
  protected readonly last = computed(() => {
    let end = this.status();
    for (const item of this.thread().below) {
      if (item.kind === 'local' && item.status.in_reply_to_id === end?.id && item.status.account.id === end?.account.id) end = item.status;
    }
    return end?.id;
  });

  constructor() {
    effect(() => {
      const [id, who] = [this.id(), this.who()];
      const current = () => untracked(() => this.id() === id && this.who() === who);
      this.status.set(null);
      this.thread.set({ above: [], below: [] });
      this.error.set('');
      this.api
        .status(id)
        .then((status) => {
          if (!current()) return;
          document.title = `${status.account.display_name}: ${new DOMParser().parseFromString(status.content, 'text/html').body.textContent?.slice(0, 60) ?? ''}`;
          this.status.set(status);
          // The rest may have to come from other servers, so the post itself does not wait for it.
          this.api.thread(status.uri).then(
            (thread) => {
              if (!current()) return;
              this.thread.set(thread);
              if (thread.above.length) afterNextRender(() => this.focus() && keepInView(this.focus()!.nativeElement), { injector: this.injector });
            },
            () => {},
          );
        })
        .catch((e: Error) => current() && this.error.set(e.message === 'Record not found' ? 'That post does not exist.' : e.message));
    });
  }
}
