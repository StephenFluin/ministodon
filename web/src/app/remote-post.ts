import { DatePipe } from '@angular/common';
import { ChangeDetectionStrategy, Component, input, signal } from '@angular/core';
import { RemotePost } from './api';

/** A post from another server, in the feed. */
@Component({
  selector: 'app-remote-post',
  imports: [DatePipe],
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
    </article>
  `,
})
export class RemotePostCard {
  readonly post = input.required<RemotePost>();
  protected readonly shown = signal(false);
}
