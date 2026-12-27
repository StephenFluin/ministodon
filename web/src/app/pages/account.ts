import { ChangeDetectionStrategy, Component, computed, effect, inject, signal } from '@angular/core';
import { Router, RouterLink } from '@angular/router';
import { DatePipe } from '@angular/common';
import { Api, ApiError, DeadFollower } from '../api';

/** The signed-in accounts on this browser, password change and sign-out for the active one. */
@Component({
  imports: [RouterLink, DatePipe],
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

      @if (mail(); as m) {
        @if (m.available) {
          <h2>Email for &#64;{{ me.username }}</h2>
          <form (submit)="$event.preventDefault(); saveMail(address.value)">
            <label for="address">Email me about direct messages and replies at</label>
            <input id="address" #address type="text" inputmode="email" autocomplete="email" [value]="m.email" placeholder="Leave empty for no email" />
            @if (mailNote()) {
              <p [class.error]="mailFailed()" [attr.role]="mailFailed() ? 'alert' : 'status'">{{ mailNote() }}</p>
            }
            <button type="submit">Save</button>
          </form>
        }
      }

      @if (dead().length) {
        <h2>Followers on servers that stopped answering</h2>
        @for (d of dead(); track d.account.uri) {
          <p class="line small">
            <span><strong>{{ d.account.name }}</strong> <span class="muted">&#64;{{ d.account.acct }}</span></span>
            <span class="muted">{{ d.server }} · silent since {{ d.since | date: 'MMM d, y' }}</span>
          </p>
        }
        @if (deadNote()) {
          <p class="error" role="alert">{{ deadNote() }}</p>
        }
        <button type="button" (click)="removeDead()" [disabled]="busy()">Remove {{ dead().length === 1 ? 'this follower' : 'these ' + dead().length + ' followers' }}</button>
      } @else if (removed()) {
        <p role="status">Removed {{ removed() }} {{ removed() === 1 ? 'follower' : 'followers' }}.</p>
      }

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

  protected readonly mail = signal<{ email: string; available: boolean } | null>(null);
  protected readonly dead = signal<DeadFollower[]>([]);
  protected readonly deadNote = signal('');
  protected readonly removed = signal(0);
  protected readonly mailNote = signal('');
  protected readonly mailFailed = signal(false);
  private readonly who = computed(() => this.api.me()?.id ?? '');

  constructor() {
    if (!this.api.me()) this.router.navigate(['/sign-in']);
    // The setting belongs to the active account: read it again after switching.
    effect(() => {
      this.mail.set(null);
      this.mailNote.set('');
      this.dead.set([]);
      this.removed.set(0);
      if (!this.who()) return;
      this.api.notifications().then((m) => this.mail.set(m), () => undefined);
      this.api.deadFollowers().then((d) => this.dead.set(d), () => undefined);
    });
  }

  protected async removeDead(): Promise<void> {
    this.busy.set(true);
    this.deadNote.set('');
    try {
      const { removed } = await this.api.removeDeadFollowers();
      this.dead.set([]);
      this.removed.set(removed);
    } catch (e) {
      this.deadNote.set((e as Error).message);
    } finally {
      this.busy.set(false);
    }
  }

  protected async saveMail(email: string): Promise<void> {
    try {
      await this.api.setNotificationEmail(email);
      this.mailFailed.set(false);
      this.mailNote.set(email.trim() ? 'Saved.' : 'Saved. No email will be sent.');
    } catch (e) {
      this.mailFailed.set(true);
      this.mailNote.set((e as Error).message);
    }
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
