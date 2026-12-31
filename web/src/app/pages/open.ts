import { afterNextRender, ChangeDetectionStrategy, Component, computed, effect, ElementRef, inject, Injector, input, signal, viewChild } from '@angular/core';
import { Router, RouterLink } from '@angular/router';
import { Api, Lookup, Thread } from '../api';
import { RemotePostCard } from '../remote-post';
import { keepInView, ThreadItems } from '../thread-items';

/** A post or an account on another server, opened from a link such as `/?uri=<its address>`. */
@Component({
  imports: [RouterLink, RemotePostCard, ThreadItems],
  changeDetection: ChangeDetectionStrategy.OnPush,
  template: `
    @if (!address()) {
      <p class="error" role="alert">That link has no usable address.</p>
    } @else if (!api.me()) {
      <h1>Sign in to open this</h1>
      <p><a routerLink="/sign-in">Sign in</a> · <a [href]="address()" rel="noopener noreferrer">Open the original</a></p>
    } @else if (error()) {
      <p class="error" role="alert">{{ error() }}</p>
      <p><a [href]="address()" rel="noopener noreferrer">Open the original</a></p>
    } @else if (found(); as f) {
      @if (f.kind === 'post') {
        <app-thread-items [items]="thread().above" />
        <div #focus><app-remote-post [post]="f.post" [focused]="true" /></div>
        <p><a [href]="f.post.url" target="_blank" rel="noopener noreferrer">Open the original</a></p>
        <app-thread-items [items]="thread().below" />
      } @else if (f.kind === 'account') {
        <div class="card row">
          <a class="author" [href]="f.account.url" target="_blank" rel="noopener noreferrer">
            @if (f.account.avatar) {
              <img class="face" [src]="f.account.avatar" alt="" width="40" height="40" />
            }
            <span>
              <strong>{{ f.account.name }}</strong> <span class="muted small handle">&#64;{{ f.account.acct }}</span>
            </span>
          </a>
          @if (state() === 'accepted') {
            <span class="muted small">Following</span>
          } @else if (state()) {
            <span class="muted small">Waiting for their server</span>
          } @else {
            <button type="button" class="primary" (click)="follow(f.account.uri)" [disabled]="busy()">Follow</button>
          }
        </div>
        <p><a routerLink="/messages/with" [queryParams]="{ who: f.account.uri }">Message</a></p>
      }
    } @else {
      <p class="muted">Loading…</p>
    }
  `,
})
export class OpenPage {
  /** The address, from the link's `uri` parameter. */
  readonly uri = input('');
  protected readonly api = inject(Api);
  private readonly router = inject(Router);
  private readonly injector = inject(Injector);
  protected readonly thread = signal<Thread>({ above: [], below: [] });
  private readonly focus = viewChild<ElementRef<HTMLElement>>('focus');
  protected readonly found = signal<Lookup | null>(null);
  protected readonly state = signal<string | null>(null);
  protected readonly error = signal('');
  protected readonly busy = signal(false);
  /** Only web addresses: the link came from another site. */
  protected readonly address = computed(() => (/^https:\/\/[^\s]+$/.test(this.uri().trim()) ? this.uri().trim() : ''));
  private readonly who = computed(() => this.api.me()?.id ?? '');

  constructor() {
    effect(() => {
      const address = this.address();
      this.found.set(null);
      this.thread.set({ above: [], below: [] });
      this.error.set('');
      if (!address || !this.who()) return;
      this.api.open(address).then(
        (f) => {
          if (address !== this.address()) return;
          if (f.kind === 'local') return void this.router.navigateByUrl(f.path, { replaceUrl: true });
          this.state.set(f.kind === 'account' ? f.following : null);
          this.found.set(f);
          if (f.kind !== 'post') return;
          this.api.thread(f.post.uri).then(
            (thread) => {
              if (this.found() !== f) return;
              this.thread.set(thread);
              if (thread.above.length) afterNextRender(() => this.focus() && keepInView(this.focus()!.nativeElement), { injector: this.injector });
            },
            () => {},
          );
        },
        (e: Error) => this.error.set(e.message),
      );
    });
  }

  protected async follow(uri: string): Promise<void> {
    this.busy.set(true);
    try {
      const person = await this.api.follow(uri);
      this.state.set(person.state ?? 'pending');
    } catch (e) {
      this.error.set((e as Error).message);
    } finally {
      this.busy.set(false);
    }
  }
}
