import { ChangeDetectionStrategy, Component, inject } from '@angular/core';
import { RouterLink, RouterOutlet } from '@angular/router';
import { Api } from './api';

@Component({
  selector: 'app-root',
  imports: [RouterOutlet, RouterLink],
  changeDetection: ChangeDetectionStrategy.OnPush,
  template: `
    <header class="top">
      <a routerLink="/" class="brand">{{ host }}</a>
      <nav aria-label="Main">
        @if (api.me(); as me) {
          <a [routerLink]="['/@' + me.username]">&#64;{{ me.username }}</a>
          <a routerLink="/compose" class="button primary">New post</a>
        } @else {
          <a routerLink="/compose">Sign in</a>
        }
      </nav>
    </header>
    <main><router-outlet /></main>
  `,
})
export class App {
  protected readonly api = inject(Api);
  protected readonly host = location.host;
}
