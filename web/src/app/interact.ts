import { afterRenderEffect, ChangeDetectionStrategy, Component, ElementRef, inject, Injectable, input, signal, viewChild } from '@angular/core';
import { Api } from './api';

export interface Interaction {
  kind: 'follow' | 'reply' | 'boost' | 'like';
  /** The address of the post, or of the account for a follow. */
  uri: string;
  /** Whose it is. */
  name: string;
}

/** What a visitor without an account here asked to do; the box below is open while it is set. */
@Injectable({ providedIn: 'root' })
export class Interact {
  readonly wanted = signal<Interaction | null>(null);
}

const SERVER_KEY = 'ministodon.server';
const TITLES = { follow: 'Follow', reply: 'Reply to', boost: 'Boost a post by', like: 'Like a post by' };

/** Asks a visitor for their own server and sends them there to finish. */
@Component({
  selector: 'app-interact',
  changeDetection: ChangeDetectionStrategy.OnPush,
  host: { '(window:pagehide)': 'close()' },
  template: `
    <dialog #box aria-labelledby="interact-title" (close)="closed()" (click)="outside($event)">
      @if (interact.wanted(); as w) {
        <form (submit)="$event.preventDefault(); go(server.value)">
          <h2 id="interact-title">{{ titles[w.kind] }} {{ w.name }}</h2>
          <p class="muted small">
            You need a free account on Mastodon or another fediverse server.
            <a href="https://joinmastodon.org/" target="_blank" rel="noopener">Learn more or join</a>
          </p>
          <label for="interact-server">Your server or handle</label>
          <input id="interact-server" #server type="text" inputmode="url" autocapitalize="none" autocomplete="off" spellcheck="false" autofocus required placeholder="mastodon.social" [value]="last()" />
          @if (error()) {
            <p class="error" role="alert">{{ error() }}</p>
          }
          <div class="choices">
            <button type="button" (click)="close()">Cancel</button>
            <button type="submit" class="primary" [disabled]="busy()">{{ busy() ? 'Opening…' : 'Continue' }}</button>
          </div>
        </form>
      }
    </dialog>
  `,
})
export class InteractBox {
  protected readonly interact = inject(Interact);
  private readonly api = inject(Api);
  private readonly box = viewChild.required<ElementRef<HTMLDialogElement>>('box');
  protected readonly titles = TITLES;
  protected readonly last = signal(localStorage.getItem(SERVER_KEY) ?? '');
  protected readonly busy = signal(false);
  protected readonly error = signal('');

  constructor() {
    // After rendering, so that the field is there to take the focus.
    afterRenderEffect(() => {
      const box = this.box().nativeElement;
      if (this.interact.wanted()) {
        if (!box.open) box.showModal();
      } else if (box.open) box.close();
    });
  }

  /** Escape closes the dialog by itself. The event comes late, when the box may be open again for something else. */
  protected closed(): void {
    if (!this.box().nativeElement.open) this.close();
  }

  /** The box fills the dialog, so a click on the dialog itself is on the backdrop. */
  protected outside(event: Event): void {
    if (event.target === event.currentTarget) this.close();
  }

  protected close(): void {
    this.interact.wanted.set(null);
    this.busy.set(false);
    this.error.set('');
  }

  protected async go(typed: string): Promise<void> {
    const wanted = this.interact.wanted();
    if (!wanted || this.busy()) return;
    this.busy.set(true);
    this.error.set('');
    try {
      const { template } = await this.api.interactionPage(typed);
      // Closed, or opened for something else, while the answer was on its way.
      if (this.interact.wanted() !== wanted) return;
      localStorage.setItem(SERVER_KEY, typed.trim());
      this.last.set(typed.trim());
      location.assign(template.replaceAll('{uri}', encodeURIComponent(wanted.uri)));
    } catch (e) {
      if (this.interact.wanted() !== wanted) return;
      this.error.set((e as Error).message);
      this.busy.set(false);
    }
  }
}

/** Reply, boost and like for visitors who are not signed in here. */
@Component({
  selector: 'app-visitor-actions',
  changeDetection: ChangeDetectionStrategy.OnPush,
  template: `
    <div class="actions">
      <button type="button" class="link" aria-haspopup="dialog" (click)="ask('reply')">Reply</button>
      <button type="button" class="link" aria-haspopup="dialog" (click)="ask('boost')">Boost</button>
      <button type="button" class="link" aria-haspopup="dialog" (click)="ask('like')">Like</button>
    </div>
  `,
})
export class VisitorActions {
  readonly uri = input.required<string>();
  readonly name = input.required<string>();
  private readonly interact = inject(Interact);

  protected ask(kind: Interaction['kind']): void {
    this.interact.wanted.set({ kind, uri: this.uri(), name: this.name() });
  }
}
