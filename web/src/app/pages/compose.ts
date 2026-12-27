import { ChangeDetectionStrategy, Component, computed, inject, signal } from '@angular/core';
import { ActivatedRoute, Router } from '@angular/router';
import { Api } from '../api';

interface Picked {
  file: File;
  preview: string;
  alt: string;
}

const LIMIT = 500;

/** Sign in with an access token, then write a post with images or a poll. */
@Component({
  changeDetection: ChangeDetectionStrategy.OnPush,
  template: `
    @if (api.me(); as me) {
      <h1>{{ replyTo ? 'Add to thread' : 'New post' }}</h1>
      <p class="muted">
        Posting as <strong>&#64;{{ me.username }}</strong>.
        <button type="button" class="link" (click)="api.signOut()">Sign out</button>
      </p>
      <form (submit)="$event.preventDefault(); send()">
        <label for="text">Post</label>
        <textarea id="text" rows="6" [value]="text()" (input)="text.set($any($event.target).value)" [attr.aria-describedby]="'count'"></textarea>
        <p id="count" class="small" [class.error]="left() < 0" [class.muted]="left() >= 0">{{ left() }} characters left</p>

        @if (!pollOn()) {
          <label for="images">Images (up to 4)</label>
          <input id="images" type="file" accept="image/jpeg,image/png,image/gif,image/webp,image/avif,video/mp4" multiple (change)="pick($event)" />
          @for (p of images(); track p.preview; let i = $index) {
            <div class="picked">
              <img [src]="p.preview" alt="" />
              <span>
                <label [for]="'alt' + i">Description for people who can't see image {{ i + 1 }}</label>
                <input [id]="'alt' + i" type="text" [value]="p.alt" (input)="setAlt(i, $any($event.target).value)" />
              </span>
              <button type="button" (click)="remove(i)" [attr.aria-label]="'Remove image ' + (i + 1)">Remove</button>
            </div>
          }
        }

        @if (!images().length) {
          <label class="check"><input type="checkbox" [checked]="pollOn()" (change)="pollOn.set($any($event.target).checked)" /> Add a poll</label>
        }
        @if (pollOn()) {
          <fieldset>
            <legend>Poll</legend>
            @for (o of options(); track $index; let i = $index) {
              <label [for]="'opt' + i">Option {{ i + 1 }}{{ i > 1 ? ' (optional)' : '' }}</label>
              <input [id]="'opt' + i" type="text" maxlength="50" [value]="o" (input)="setOption(i, $any($event.target).value)" />
            }
            <label for="hours">Open for</label>
            <select id="hours" [value]="hours()" (change)="hours.set(+$any($event.target).value)">
              <option value="1">1 hour</option>
              <option value="6">6 hours</option>
              <option value="24">1 day</option>
              <option value="72">3 days</option>
              <option value="168">7 days</option>
            </select>
          </fieldset>
        }

        @if (error()) {
          <p class="error" role="alert">{{ error() }}</p>
        }
        <button type="submit" class="primary" [disabled]="!canSend()">{{ sending() ? 'Posting…' : 'Post' }}</button>
      </form>
    } @else {
      <h1>Sign in</h1>
      <p class="muted">
        Paste an access token for your account. Create one on the server with
        <code>ministodon token create &lt;username&gt;</code>. It is kept in this browser only.
      </p>
      <form (submit)="$event.preventDefault(); signIn(token.value)">
        <label for="token">Access token</label>
        <input id="token" #token type="password" autocomplete="off" />
        @if (error()) {
          <p class="error" role="alert">{{ error() }}</p>
        }
        <button type="submit" class="primary">Sign in</button>
      </form>
    }
  `,
})
export class ComposePage {
  protected readonly api = inject(Api);
  private readonly router = inject(Router);
  protected readonly replyTo: string | undefined = inject(ActivatedRoute).snapshot.queryParamMap.get('reply') ?? undefined;

  protected readonly text = signal('');
  protected readonly images = signal<Picked[]>([]);
  protected readonly pollOn = signal(false);
  protected readonly options = signal(['', '', '', '']);
  protected readonly hours = signal(24);
  protected readonly sending = signal(false);
  protected readonly error = signal('');

  protected readonly left = computed(() => LIMIT - [...this.text()].length);
  private readonly filled = computed(() => this.options().map((o) => o.trim()).filter(Boolean));
  protected readonly canSend = computed(
    () =>
      !this.sending() &&
      this.left() >= 0 &&
      (this.text().trim().length > 0 || this.images().length > 0) &&
      (!this.pollOn() || this.filled().length >= 2),
  );

  protected async signIn(token: string): Promise<void> {
    this.error.set('');
    try {
      await this.api.signIn(token);
    } catch {
      this.error.set('The server did not accept that token. Check you pasted all of it.');
    }
  }

  protected pick(event: Event): void {
    const input = event.target as HTMLInputElement;
    const room = 4 - this.images().length;
    const added = [...(input.files ?? [])].slice(0, room).map((file) => ({ file, preview: URL.createObjectURL(file), alt: '' }));
    this.images.update((have) => [...have, ...added]);
    input.value = '';
  }
  protected setAlt(i: number, alt: string): void {
    this.images.update((list) => list.map((p, n) => (n === i ? { ...p, alt } : p)));
  }
  protected remove(i: number): void {
    URL.revokeObjectURL(this.images()[i].preview);
    this.images.update((list) => list.filter((_, n) => n !== i));
  }
  protected setOption(i: number, value: string): void {
    this.options.update((list) => list.map((o, n) => (n === i ? value : o)));
  }

  protected async send(): Promise<void> {
    if (!this.canSend()) return;
    this.sending.set(true);
    this.error.set('');
    try {
      const mediaIds: string[] = [];
      for (const p of this.images()) mediaIds.push((await this.api.upload(p.file, p.alt)).id);
      const poll = this.pollOn() ? { options: this.filled(), expires_in: this.hours() * 3600, multiple: false } : undefined;
      const status = await this.api.post(this.text(), { mediaIds, replyTo: this.replyTo, poll });
      await this.router.navigate(['/@' + status.account.username, status.id]);
    } catch (e) {
      this.error.set(`The post was not sent: ${(e as Error).message}`);
    } finally {
      this.sending.set(false);
    }
  }
}
