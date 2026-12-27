import { ChangeDetectionStrategy, Component, inject, signal } from '@angular/core';
import { RouterLink } from '@angular/router';
import { Account, Api } from '../api';

@Component({
  imports: [RouterLink],
  changeDetection: ChangeDetectionStrategy.OnPush,
  template: `
    <h1>Accounts on this server</h1>
    @if (error()) {
      <p class="error" role="alert">{{ error() }}</p>
    } @else if (accounts(); as list) {
      @for (a of list; track a.id) {
        <a class="card row" [routerLink]="['/@' + a.username]">
          <span>
            <strong>{{ a.display_name }}</strong> <span class="muted">&#64;{{ a.acct }}&#64;{{ domainOf(a.url) }}</span>
          </span>
          <span class="muted small">{{ a.statuses_count }} {{ a.statuses_count === 1 ? 'post' : 'posts' }} · {{ a.followers_count }} {{ a.followers_count === 1 ? 'follower' : 'followers' }}</span>
        </a>
      } @empty {
        <p class="muted">No accounts yet.</p>
      }
    } @else {
      <p class="muted">Loading…</p>
    }
  `,
})
export class HomePage {
  private readonly api = inject(Api);
  protected readonly host = location.host;
  protected domainOf(url: string): string {
    return new URL(url).host;
  }
  protected readonly accounts = signal<Account[] | null>(null);
  protected readonly error = signal('');

  constructor() {
    this.api.directory().then(
      (list) => this.accounts.set(list),
      (e: Error) => this.error.set(e.message),
    );
  }
}
