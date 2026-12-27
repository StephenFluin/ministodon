import { DatePipe } from '@angular/common';
import { ChangeDetectionStrategy, Component, effect, inject, input, signal } from '@angular/core';
import { RouterLink } from '@angular/router';
import { Api, RemotePost } from './api';
import { HandleComplete } from './handle-complete';

/** A post from another server, with reply, boost and like for the signed-in account. */
@Component({
  selector: 'app-remote-post',
  imports: [DatePipe, RouterLink, HandleComplete],
  changeDetection: ChangeDetectionStrategy.OnPush,
  template: `
    <article class="card">
      @if (post().boosted_by; as booster) {
        <p class="muted small boost">Boosted by {{ booster.name }}</p>
      }
      <header>
        <a class="author" [href]="post().account.url" target="_blank" rel="noopener noreferrer">
          @if (post().account.avatar) {
            <img class="face" [src]="post().account.avatar" alt="" width="40" height="40" loading="lazy" />
          }
          <span>
            <strong>{{ post().account.name }}</strong>
            <span class="muted small handle">&#64;{{ post().account.acct }}</span>
          </span>
        </a>
        <a class="muted time" [href]="post().url" target="_blank" rel="noopener noreferrer">
          <time [attr.datetime]="post().created_at">{{ post().created_at | date: 'MMM d, h:mm a' }}</time>
        </a>
      </header>
      @if (post().summary && !shown()) {
        <p>
          {{ post().summary }}
          <button type="button" class="link" (click)="shown.set(true)">Show</button>
        </p>
      } @else {
        <div class="content" [innerHTML]="post().content"></div>
        @if (post().attachments.length) {
          <div class="media" [class.single]="post().attachments.length === 1">
            @for (m of post().attachments; track m.url) {
              @if (m.type === 'video') {
                <video [src]="m.url" controls preload="none" [attr.aria-label]="m.description || 'Video'"></video>
              } @else if (m.type === 'audio') {
                <audio [src]="m.url" controls preload="none" [attr.aria-label]="m.description || 'Audio'"></audio>
              } @else {
                <a [href]="m.url" target="_blank" rel="noopener"><img [src]="m.url" [alt]="m.description" loading="lazy" /></a>
              }
            }
          </div>
        }
      }
      @if (api.me()) {
        <footer class="actions">
          <button type="button" class="link" [attr.aria-expanded]="replying()" (click)="replying.set(!replying())">Reply</button>
          <button type="button" class="link" [class.on]="boosted()" [attr.aria-pressed]="boosted()" [disabled]="busy()" (click)="toggle('boost')">{{ boosted() ? 'Boosted' : 'Boost' }}</button>
          <button type="button" class="link" [class.on]="liked()" [attr.aria-pressed]="liked()" [disabled]="busy()" (click)="toggle('like')">{{ liked() ? 'Liked' : 'Like' }}</button>
          @if (replied(); as path) {
            <a [routerLink]="path">Your reply</a>
          }
        </footer>
        @if (error()) {
          <p class="error" role="alert">{{ error() }}</p>
        }
        @if (replying()) {
          <form (submit)="$event.preventDefault(); send(box)">
            <label [for]="'reply-' + post().id">Reply to {{ post().account.name }}</label>
            <textarea [id]="'reply-' + post().id" #box rows="3" maxlength="5000" appHandles required></textarea>
            <button type="submit" class="primary" [disabled]="busy()">Reply</button>
          </form>
        }
      }
    </article>
  `,
})
export class RemotePostCard {
  readonly post = input.required<RemotePost>();
  protected readonly api = inject(Api);
  protected readonly shown = signal(false);
  protected readonly liked = signal(false);
  protected readonly boosted = signal(false);
  protected readonly replying = signal(false);
  protected readonly replied = signal('');
  protected readonly busy = signal(false);
  protected readonly error = signal('');

  constructor() {
    effect(() => {
      this.liked.set(!!this.post().liked);
      this.boosted.set(!!this.post().boosted);
    });
  }

  protected async toggle(kind: 'like' | 'boost'): Promise<void> {
    const state = kind === 'like' ? this.liked : this.boosted;
    const on = !state();
    this.busy.set(true);
    this.error.set('');
    try {
      await this.api.react(this.post().uri, kind, on);
      state.set(on);
    } catch (e) {
      this.error.set((e as Error).message);
    } finally {
      this.busy.set(false);
    }
  }

  protected async send(box: HTMLTextAreaElement): Promise<void> {
    if (!box.value.trim()) return;
    this.busy.set(true);
    this.error.set('');
    try {
      const { path } = await this.api.reply(this.post().uri, box.value);
      this.replied.set(path);
      this.replying.set(false);
    } catch (e) {
      this.error.set((e as Error).message);
    } finally {
      this.busy.set(false);
    }
  }
}
