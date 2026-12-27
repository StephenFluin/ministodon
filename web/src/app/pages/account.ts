import { ChangeDetectionStrategy, Component, inject, signal } from '@angular/core';
import { Router, RouterLink } from '@angular/router';
import { Api, ApiError } from '../api';

/** The signed-in accounts on this browser, password change and sign-out for the active one. */
@Component({
  imports: [RouterLink],
  changeDetection: ChangeDetectionStrategy.OnPush,
  template: `
    @if (api.me(); as me) {
      <h1>Account</h1>
      <h2>Signed in on this browser</h2>
      @for (a of api.accounts(); track a.id) {
        <div class="card row">
          <span><strong>{{ a.display_name }}</strong> <span class="muted">&#64;{{ a.username }}</span></span>
          @if (a.id === me.id) {
            <span class="muted small">Active</span>
          } @else {
            <button type="button" (click)="api.switchTo(a.id)">Switch to &#64;{{ a.username }}</button>
          }
        </div>
      }
      <p><a routerLink="/sign-in">Add another account</a></p>

      <h2>Change password for &#64;{{ me.username }}</h2>
      <form (submit)="$event.preventDefault(); change(current, next)">
        <label for="current">Current password</label>
        <input id="current" #current type="password" autocomplete="current-password" required />
        <label for="next">New password (at least 10 characters)</label>
        <input id="next" #next type="password" autocomplete="new-password" minlength="10" required />
        @if (error()) {
          <p class="error" role="alert">{{ error() }}</p>
        }
        @if (done()) {
          <p role="status">Password changed. Other browsers signed in as &#64;{{ me.username }} have been signed out.</p>
        }
        <button type="submit" [disabled]="busy()">Change password</button>
      </form>

      <h2>Sign out</h2>
      <button type="button" (click)="signOut()">Sign out &#64;{{ me.username }}</button>
    }
  `,
})
export class AccountPage {
  protected readonly api = inject(Api);
  private readonly router = inject(Router);
  protected readonly busy = signal(false);
  protected readonly error = signal('');
  protected readonly done = signal(false);

  constructor() {
    if (!this.api.me()) this.router.navigate(['/sign-in']);
  }

  protected async change(current: HTMLInputElement, next: HTMLInputElement): Promise<void> {
    this.busy.set(true);
    this.error.set('');
    this.done.set(false);
    try {
      await this.api.changePassword(current.value, next.value);
      current.value = next.value = '';
      this.done.set(true);
    } catch (e) {
      const wrong = e instanceof ApiError && e.status === 401;
      this.error.set(wrong ? 'The current password is not right.' : (e as Error).message.replace('Validation failed: ', ''));
    } finally {
      this.busy.set(false);
    }
  }

  protected async signOut(): Promise<void> {
    await this.api.signOut();
    await this.router.navigate([this.api.me() ? '/account' : '/']);
  }
}
