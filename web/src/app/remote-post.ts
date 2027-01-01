import { DatePipe } from '@angular/common';
import { ChangeDetectionStrategy, Component, effect, inject, input, signal } from '@angular/core';
import { RouterLink } from '@angular/router';
import { Api, RemotePost } from './api';
import { DropFiles, MEDIA_TYPES } from './drop-files';
import { HandleComplete } from './handle-complete';
import { LinkCard } from './link-card';
import { VisitorActions } from './interact';

/** A post from another server, with reply, boost and like for the signed-in account. */
@Component({
  selector: 'app-remote-post',
  imports: [DatePipe, RouterLink, HandleComplete, DropFiles, VisitorActions, LinkCard],
  changeDetection: ChangeDetectionStrategy.OnPush,
  template: `
    <article class="card" [class.focus]="focused()">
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
        @if (api.me()) {
          <a class="muted time" routerLink="/authorize_interaction" [queryParams]="{ uri: post().uri }">
            <time [attr.datetime]="post().created_at">{{ post().created_at | date: 'MMM d, h:mm a' }}</time>
          </a>
        } @else {
          <a class="muted time" [href]="post().url" target="_blank" rel="noopener noreferrer">
            <time [attr.datetime]="post().created_at">{{ post().created_at | date: 'MMM d, h:mm a' }}</time>
          </a>
        }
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
        @if (post().card || post().card_waiting) {
          <app-link-card [uri]="post().uri" [card]="post().card" [waiting]="post().card_waiting" />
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
          <form (appDropFiles)="add($event)" (submit)="$event.preventDefault(); send(box)">
            <label [for]="'reply-' + post().id">Reply to {{ post().account.name }}</label>
            <textarea [id]="'reply-' + post().id" #box rows="3" maxlength="5000" appHandles></textarea>
            <label [for]="'reply-images-' + post().id">Images (up to 4)</label>
            <input [id]="'reply-images-' + post().id" type="file" [accept]="mediaTypes" multiple (change)="pick($event)" />
            @for (p of images(); track p.preview; let i = $index) {
              <div class="picked">
                <img [src]="p.preview" alt="" />
                <span>
                  <label [for]="'reply-alt-' + post().id + '-' + i">Description for people who can't see image {{ i + 1 }}</label>
                  <input [id]="'reply-alt-' + post().id + '-' + i" type="text" [value]="p.alt" (input)="setAlt(i, $any($event.target).value)" />
                </span>
                <button type="button" (click)="remove(i)" [attr.aria-label]="'Remove image ' + (i + 1)">Remove</button>
              </div>
            }
            <button type="submit" class="primary" [disabled]="busy()">{{ busy() ? 'Sending…' : 'Reply' }}</button>
          </form>
        }
      } @else {
        <app-visitor-actions [uri]="post().uri" [name]="post().account.name" />
      }
    </article>
  `,
})
export class RemotePostCard {
  readonly post = input.required<RemotePost>();
  /** The post a page is about, as opposed to the rest of its thread. */
  readonly focused = input(false);
  protected readonly api = inject(Api);
  protected readonly mediaTypes = MEDIA_TYPES;
  protected readonly shown = signal(false);
  protected readonly liked = signal(false);
  protected readonly boosted = signal(false);
  protected readonly replying = signal(false);
  protected readonly replied = signal('');
  protected readonly busy = signal(false);
  protected readonly error = signal('');
  protected readonly images = signal<{ file: File; preview: string; alt: string }[]>([]);

  protected pick(event: Event): void {
    const input = event.target as HTMLInputElement;
    this.add([...(input.files ?? [])]);
    input.value = '';
  }
  protected add(files: File[]): void {
    this.error.set('');
    const usable = files.filter((file) => MEDIA_TYPES.split(',').includes(file.type));
    const room = 4 - this.images().length;
    if (usable.length < files.length) this.error.set('Only JPEG, PNG, GIF, WebP and AVIF images and MP4 videos can be attached.');
    else if (usable.length > room) this.error.set('A post can have up to 4 images.');
    const added = usable.slice(0, room).map((file) => ({ file, preview: URL.createObjectURL(file), alt: '' }));
    this.images.update((have) => [...have, ...added]);
  }
  protected setAlt(i: number, alt: string): void {
    this.images.update((list) => list.map((p, n) => (n === i ? { ...p, alt } : p)));
  }
  protected remove(i: number): void {
    this.error.set('');
    URL.revokeObjectURL(this.images()[i].preview);
    this.images.update((list) => list.filter((_, n) => n !== i));
  }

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
    if (!box.value.trim() && !this.images().length) return;
    this.busy.set(true);
    this.error.set('');
    try {
      const mediaIds: string[] = [];
      for (const p of this.images()) mediaIds.push((await this.api.upload(p.file, p.alt)).id);
      const { path } = await this.api.reply(this.post().uri, box.value, mediaIds);
      for (const p of this.images()) URL.revokeObjectURL(p.preview);
      this.images.set([]);
      this.replied.set(path);
      this.replying.set(false);
    } catch (e) {
      this.error.set((e as Error).message);
    } finally {
      this.busy.set(false);
    }
  }
}
