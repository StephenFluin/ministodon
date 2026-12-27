import { ChangeDetectionStrategy, Component, effect, inject, input, signal } from '@angular/core';
import { RouterLink } from '@angular/router';
import { Api, Status } from '../api';
import { StatusCard } from '../status-card';

@Component({
  imports: [StatusCard, RouterLink],
  changeDetection: ChangeDetectionStrategy.OnPush,
  template: `
    @if (error()) {
      <p class="error" role="alert">{{ error() }}</p>
    } @else if (status(); as s) {
      @for (a of before(); track a.id) {
        <app-status-card [status]="a" />
      }
      <app-status-card [status]="s" [focused]="true" />
      @for (d of after(); track d.id) {
        <app-status-card [status]="d" />
      }
      @if (api.me()?.id === s.account.id) {
        <a class="button" routerLink="/compose" [queryParams]="{ reply: (after().at(-1) ?? s).id }">Add to this thread</a>
      }
    } @else {
      <p class="muted">Loading…</p>
    }
  `,
})
export class PostPage {
  protected readonly api = inject(Api);
  readonly user = input.required<string>();
  readonly id = input.required<string>();

  protected readonly status = signal<Status | null>(null);
  protected readonly before = signal<Status[]>([]);
  protected readonly after = signal<Status[]>([]);
  protected readonly error = signal('');

  constructor() {
    effect(() => {
      const id = this.id();
      this.status.set(null);
      this.error.set('');
      Promise.all([this.api.status(id), this.api.context(id)])
        .then(([status, context]) => {
          document.title = `${status.account.display_name}: ${new DOMParser().parseFromString(status.content, 'text/html').body.textContent?.slice(0, 60) ?? ''}`;
          this.status.set(status);
          this.before.set(context.ancestors);
          this.after.set(context.descendants);
        })
        .catch((e: Error) => this.error.set(e.message === 'Record not found' ? 'That post does not exist.' : e.message));
    });
  }
}
