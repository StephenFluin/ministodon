import { ChangeDetectionStrategy, Component, computed, effect, inject, input, signal } from '@angular/core';
import { Router, RouterLink } from '@angular/router';
import { Api, Lookup } from '../api';
import { RemotePostCard } from '../remote-post';

/** A post or an account on another server, opened from a link such as `/?uri=<its address>`. */
@Component({
  imports: [RouterLink, RemotePostCard],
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
        <app-remote-post [post]="f.post" />
        <p><a [href]="f.post.url" target="_blank" rel="noopener noreferrer">Open the original</a></p>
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
      this.error.set('');
      if (!address || !this.who()) return;
      this.api.open(address).then(
        (f) => {
          if (address !== this.address()) return;
          if (f.kind === 'local') return void this.router.navigateByUrl(f.path, { replaceUrl: true });
          this.state.set(f.kind === 'account' ? f.following : null);
          this.found.set(f);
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
