import { ChangeDetectionStrategy, Component, input } from '@angular/core';
import { ThreadItem } from './api';
import { RemotePostCard } from './remote-post';
import { StatusCard } from './status-card';

/** The posts before or after the one a page is about, from this server and others. */
@Component({
  selector: 'app-thread-items',
  imports: [StatusCard, RemotePostCard],
  changeDetection: ChangeDetectionStrategy.OnPush,
  template: `
    @for (item of items(); track key(item)) {
      @switch (item.kind) {
        @case ('local') {
          <app-status-card [status]="item.status" />
        }
        @case ('remote') {
          <app-remote-post [post]="item.post" />
        }
        @case ('link') {
          <p class="muted small">In reply to <a [href]="item.uri" target="_blank" rel="noopener noreferrer">a post on {{ host(item.uri) }}</a></p>
        }
      }
    }
  `,
})
export class ThreadItems {
  readonly items = input.required<ThreadItem[]>();

  protected key(item: ThreadItem): string {
    return item.kind === 'local' ? item.status.id : item.kind === 'remote' ? item.post.uri : item.uri;
  }
  protected host(uri: string): string {
    try {
      return new URL(uri).host;
    } catch {
      return 'another server';
    }
  }
}

/**
 * Keeps the post a page is about in view once earlier posts appear above it, unless the
 * reader has already scrolled.
 */
export function keepInView(element: HTMLElement): void {
  if (window.scrollY > 0) return;
  requestAnimationFrame(() => {
    const { bottom } = element.getBoundingClientRect();
    if (bottom > window.innerHeight) element.scrollIntoView({ block: 'center' });
  });
}
