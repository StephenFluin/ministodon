import { ChangeDetectionStrategy, Component, inject, signal } from '@angular/core';
import { Router } from '@angular/router';
import { Api, ApiError } from '../api';

/** Sign in with a username and password. Signing in while already signed in adds a second account. */
@Component({
  changeDetection: ChangeDetectionStrategy.OnPush,
  template: `
    <h1>{{ api.me() ? 'Add another account' : 'Sign in' }}</h1>
    @if (api.me(); as me) {
      <p class="muted">You are signed in as &#64;{{ me.username }}. Signing in here adds a second account you can switch to.</p>
    }
    @if (google()) {
      <p><a class="button primary" href="/auth/google">Sign in with Google</a></p>
      <p class="muted small">Signs you in to every account linked to your Google account.</p>
      <h2>Or with a password</h2>
    }
    <form (submit)="$event.preventDefault(); signIn(username.value, password.value)">
      <label for="username">Username</label>
      <input id="username" #username type="text" autocomplete="username" autocapitalize="none" spellcheck="false" required />
      <label for="password">Password</label>
      <input id="password" #password type="password" autocomplete="current-password" required />
      @if (error()) {
        <p class="error" role="alert">{{ error() }}</p>
      }
      <button type="submit" class="primary" [disabled]="busy()">{{ busy() ? 'Signing in…' : 'Sign in' }}</button>
    </form>

    <details>
      <summary>Sign in with an access token instead</summary>
      <p class="muted">
        For an account with no password yet. Create a token on the server with
        <code>ministodon token create &lt;username&gt;</code>, or set a password with
        <code>ministodon password set &lt;username&gt;</code>.
      </p>
      <form (submit)="$event.preventDefault(); useToken(token.value)">
        <label for="token">Access token</label>
        <input id="token" #token type="password" autocomplete="off" />
        <button type="submit" [disabled]="busy()">Use token</button>
      </form>
    </details>
  `,
})
export class SignInPage {
  protected readonly api = inject(Api);
  private readonly router = inject(Router);
  protected readonly busy = signal(false);
  protected readonly error = signal('');
  protected readonly google = signal(false);

  constructor() {
    this.api.signInMethods().then((m) => this.google.set(m.google), () => undefined);
    // Coming back from Google: a one-time code in the fragment, or the reason it failed.
    const code = new URLSearchParams(location.hash.slice(1)).get('google');
    const failed = new URLSearchParams(location.search).get('google_error');
    if (code) {
      history.replaceState(null, '', '/sign-in');
      this.attempt(() => this.api.redeemGoogle(code), 'That sign-in has run out. Try again.');
    } else if (failed) {
      history.replaceState(null, '', '/sign-in');
      this.error.set(failed);
    }
  }

  protected signIn(username: string, password: string): Promise<void> {
    return this.attempt(() => this.api.signIn(username, password), 'Wrong username or password.');
  }
  protected useToken(token: string): Promise<void> {
    return this.attempt(() => this.api.signInWithToken(token), 'The server did not accept that token. Check you pasted all of it.');
  }

  private async attempt(signIn: () => Promise<void>, wrong: string): Promise<void> {
    this.busy.set(true);
    this.error.set('');
    try {
      await signIn();
      await this.router.navigate(['/@' + this.api.me()!.username]);
    } catch (e) {
      // The server's own words for a lockout say how long to wait.
      this.error.set(e instanceof ApiError && e.status === 401 ? wrong : (e as Error).message);
    } finally {
      this.busy.set(false);
    }
  }
}
