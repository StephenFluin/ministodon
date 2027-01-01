import { DatePipe } from '@angular/common';
import { ChangeDetectionStrategy, Component, computed, inject, input } from '@angular/core';
import { RouterLink } from '@angular/router';
import { Api, Status } from './api';
import { VisitorActions } from './interact';
import { LinkCard } from './link-card';
import { mediaSrc } from './media';

/** One post: text, images, poll results, and the counts other servers have sent back. */
@Component({
  selector: 'app-status-card',
  imports: [RouterLink, DatePipe, VisitorActions, LinkCard],
  changeDetection: ChangeDetectionStrategy.OnPush,
  template: `
    <article class="card" [class.focus]="focused()">
      <header>
        <a class="author" [routerLink]="['/@' + status().account.username]">
          <strong>{{ status().account.display_name }}</strong>
          <span class="muted">&#64;{{ status().account.username }}</span>
        </a>
        <a class="muted time" [routerLink]="['/@' + status().account.username, status().id]">
          <time [attr.datetime]="status().created_at">{{ status().created_at | date: 'MMM d, y, h:mm a' }}</time>
        </a>
      </header>
      <div class="content" [innerHTML]="status().content"></div>
      @if (status().media_attachments.length) {
        <div class="media" [class.single]="status().media_attachments.length === 1">
          @for (m of status().media_attachments; track m.id) {
            <a [href]="src(m.url)" target="_blank" rel="noopener">
              @if (m.type === 'video') {
                <video [src]="src(m.url)" controls [attr.aria-label]="m.description || 'Video'"></video>
              } @else {
                <img [src]="src(m.url)" [alt]="m.description" loading="lazy" />
              }
            </a>
          }
        </div>
      }
      @if (status().card || status().card_waiting) {
        <app-link-card [uri]="status().uri" [card]="status().card" [waiting]="status().card_waiting" />
      }
      @if (status().poll; as poll) {
        <ul class="poll">
          @for (o of poll.options; track $index) {
            <li>
              <span class="bar" [style.width.%]="share(o.votes_count)"></span>
              <span class="label">{{ o.title }}</span>
              <span class="count">{{ share(o.votes_count) }}%</span>
            </li>
          }
        </ul>
        <p class="muted small">
          {{ poll.voters_count }} {{ poll.voters_count === 1 ? 'voter' : 'voters' }} ·
          {{ poll.expired ? 'Closed' : 'Closes ' + (poll.expires_at | date: 'MMM d, h:mm a') }}
        </p>
      }
      <footer class="muted small">
        <span>{{ status().replies_count }} {{ status().replies_count === 1 ? 'reply' : 'replies' }}</span>
        <span>{{ status().reblogs_count }} {{ status().reblogs_count === 1 ? 'boost' : 'boosts' }}</span>
        <span>{{ status().favourites_count }} {{ status().favourites_count === 1 ? 'like' : 'likes' }}</span>
      </footer>
      @if (!api.me()) {
        <app-visitor-actions [uri]="status().uri" [name]="status().account.display_name" />
      }
    </article>
  `,
})
export class StatusCard {
  protected readonly api = inject(Api);
  protected readonly src = mediaSrc;
  readonly status = input.required<Status>();
  /** The post this page is about, as opposed to the rest of its thread. */
  readonly focused = input(false);

  private readonly total = computed(() => this.status().poll?.votes_count ?? 0);

  protected share(votes: number): number {
    return this.total() ? Math.round((votes / this.total()) * 100) : 0;
  }
}
