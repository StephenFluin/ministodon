import { ChangeDetectionStrategy, Component, computed, DestroyRef, effect, ElementRef, inject, signal, viewChild } from '@angular/core';
import { Router, RouterLink, RouterLinkActive, RouterOutlet } from '@angular/router';
import { Api } from './api';
import { InteractBox } from './interact';

@Component({
  selector: 'app-root',
  imports: [RouterOutlet, RouterLink, RouterLinkActive, InteractBox],
  changeDetection: ChangeDetectionStrategy.OnPush,
  host: { '(document:click)': 'outside($event)', '(document:keydown.escape)': 'close(true)', '(document:visibilitychange)': 'check()' },
  template: `
    <header class="top">
      <a routerLink="/" class="brand"><img src="logo.svg" alt="" width="28" height="28" />{{ host }}</a>
      <nav aria-label="Main">
        @if (api.me(); as me) {
          <a routerLink="/" routerLinkActive="current" [routerLinkActiveOptions]="{ exact: true }">Feed</a>
          <a routerLink="/notifications" routerLinkActive="current">
            Notifications
            @if (api.unread(); as n) {
              <span class="badge">{{ n > 99 ? '99+' : n }}<span class="hidden"> unread</span></span>
            }
          </a>
          <a routerLink="/messages" routerLinkActive="current">Messages</a>
          <div class="menu" #menu>
            <button type="button" #toggle aria-haspopup="true" [attr.aria-expanded]="open()" aria-controls="account-menu" (click)="open.set(!open())">
              &#64;{{ me.username }} <span aria-hidden="true">▾</span>
            </button>
            @if (open()) {
              <div id="account-menu" class="menu-items">
                @for (a of api.accounts(); track a.id) {
                  <button type="button" [attr.aria-current]="a.id === me.id ? 'true' : null" (click)="switchTo(a.id)">
                    <strong>{{ a.display_name }}</strong> <span class="muted">&#64;{{ a.username }}</span>
                  </button>
                }
                <hr />
                <a [routerLink]="['/@' + me.username]" (click)="close()">My profile</a>
                <a routerLink="/following" (click)="close()">Following</a>
                <a routerLink="/account" (click)="close()">Account settings</a>
                @if (me.admin) {
                  <a routerLink="/admin" (click)="close()">Admin</a>
                }
                <a routerLink="/sign-in" (click)="close()">Add another account</a>
              </div>
            }
          </div>
          <a routerLink="/compose" class="button primary">New post</a>
        } @else {
          <a routerLink="/sign-in">Sign in</a>
        }
      </nav>
    </header>
    <main><router-outlet /></main>
    <app-interact />
    <footer class="site">
      Runs <a href="https://github.com/StephenFluin/ministodon" rel="noopener">Ministodon</a>, free software under the AGPL.
    </footer>
  `,
})
export class App {
  protected readonly api = inject(Api);
  private readonly router = inject(Router);
  protected readonly host = location.host;
  protected readonly open = signal(false);
  private readonly menu = viewChild<ElementRef<HTMLElement>>('menu');
  private readonly toggle = viewChild<ElementRef<HTMLElement>>('toggle');

  private readonly who = computed(() => this.api.me()?.id ?? '');

  constructor() {
    effect(() => {
      this.who();
      this.api.unread.set(0);
      this.check();
    });
    const timer = setInterval(() => this.check(), 60_000);
    inject(DestroyRef).onDestroy(() => clearInterval(timer));
  }

  /** Asks for the unread count, but not from a tab nobody is looking at. */
  protected check(): void {
    if (!document.hidden) this.api.checkUnread().catch(() => {});
  }

  protected close(refocus = false): void {
    if (this.open() && refocus) this.toggle()?.nativeElement.focus();
    this.open.set(false);
  }

  protected outside(event: Event): void {
    if (this.open() && !this.menu()?.nativeElement.contains(event.target as Node)) this.close();
  }

  /** Acts as another signed-in account. A page about the old account becomes the same page for the new one. */
  protected switchTo(id: string): void {
    const before = this.api.me();
    this.api.switchTo(id);
    this.close(true);
    const now = this.api.me();
    if (before && now && before.id !== now.id && this.router.url.split('?')[0] === '/@' + before.username) {
      this.router.navigate(['/@' + now.username]);
    }
  }
}
