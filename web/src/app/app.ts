import { ChangeDetectionStrategy, Component, inject } from '@angular/core';
import { Router, RouterLink, RouterOutlet } from '@angular/router';
import { Api } from './api';

@Component({
  selector: 'app-root',
  imports: [RouterOutlet, RouterLink],
  changeDetection: ChangeDetectionStrategy.OnPush,
  template: `
    <header class="top">
      <a routerLink="/" class="brand"><img src="logo.svg" alt="" width="28" height="28" />{{ host }}</a>
      <nav aria-label="Main">
        @if (api.me(); as me) {
          <label class="switcher">
            <span class="visually-hidden">Active account</span>
            <select (change)="choose($any($event.target))">
              @for (a of api.accounts(); track a.id) {
                <option [value]="a.id" [selected]="a.id === me.id">&#64;{{ a.username }}</option>
              }
              <option value="add">Add another account…</option>
              <option value="manage">Account settings…</option>
              @if (me.admin) {
                <option value="admin">Admin…</option>
              }
            </select>
          </label>
          <a routerLink="/compose" class="button primary">New post</a>
        } @else {
          <a routerLink="/sign-in">Sign in</a>
        }
      </nav>
    </header>
    <main><router-outlet /></main>
    <footer class="site">
      Runs <a href="https://github.com/StephenFluin/ministodon" rel="noopener">Ministodon</a>, free software under the AGPL.
    </footer>
  `,
})
export class App {
  protected readonly api = inject(Api);
  private readonly router = inject(Router);
  protected readonly host = location.host;

  /** The account menu: pick who you are acting as, or go and add or manage accounts. */
  protected choose(select: HTMLSelectElement): void {
    const value = select.value;
    if (value === 'add' || value === 'manage' || value === 'admin') {
      // The menu should keep showing who is active, not the action just picked.
      select.value = this.api.me()?.id ?? '';
      this.router.navigate([{ add: '/sign-in', manage: '/account', admin: '/admin' }[value]]);
    } else {
      this.api.switchTo(value);
    }
  }
}
