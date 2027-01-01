import { ChangeDetectionStrategy, Component, computed, effect, ElementRef, inject, input, signal } from '@angular/core';
import { Api, LinkPreview } from './api';
import { mediaSrc } from './media';

/**
 * The preview of the page a post links to. While the server has none yet, it is asked for
 * only once the post is on screen.
 */
@Component({
  selector: 'app-link-card',
  changeDetection: ChangeDetectionStrategy.OnPush,
  styles: ':host { display: block; min-height: 1px; }',
  template: `
    @if (shown(); as c) {
      <a class="link-card" [href]="c.url" target="_blank" rel="nofollow noopener noreferrer">
        @if (c.image && broken() !== c.image) {
          <img [src]="src(c.image)" alt="" loading="lazy" (error)="broken.set(c.image)" />
        }
        <span>
          <span class="muted small">{{ c.provider_name }}</span>
          <strong>{{ c.title }}</strong>
          @if (c.description) {
            <span class="muted small excerpt">{{ c.description }}</span>
          }
        </span>
      </a>
    }
  `,
})
export class LinkCard {
  /** The post's address. */
  readonly uri = input.required<string>();
  readonly card = input<LinkPreview | null>();
  /** The server would read the page if asked. */
  readonly waiting = input<boolean>();

  protected readonly src = mediaSrc;
  protected readonly broken = signal<string | null>(null);
  private readonly fetched = signal<LinkPreview | null>(null);
  protected readonly shown = computed(() => this.fetched() ?? this.card() ?? null);

  constructor() {
    const api = inject(Api);
    const host = inject<ElementRef<HTMLElement>>(ElementRef).nativeElement;
    effect((onCleanup) => {
      const uri = this.uri();
      this.fetched.set(null);
      if (!this.waiting()) return;
      let current = true;
      const observer = new IntersectionObserver((entries) => {
        if (!entries.some((e) => e.isIntersecting)) return;
        observer.disconnect();
        api.card(uri).then(
          ({ card }) => current && this.fetched.set(card),
          () => {},
        );
      });
      observer.observe(host);
      onCleanup(() => {
        current = false;
        observer.disconnect();
      });
    });
  }
}
