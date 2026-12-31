import { Routes, UrlMatchResult, UrlSegment } from '@angular/router';

/** Matches `/@name` and `/@name/<post id>`, the addresses Mastodon uses for profiles and posts. */
function handle(wantPost: boolean) {
  return (segments: UrlSegment[]): UrlMatchResult | null => {
    if (segments.length !== (wantPost ? 2 : 1) || !segments[0].path.startsWith('@')) return null;
    const posParams: Record<string, UrlSegment> = { user: new UrlSegment(segments[0].path.slice(1), {}) };
    if (wantPost) posParams['id'] = segments[1];
    return { consumed: segments, posParams };
  };
}

/** True when the address carries `?uri=…`. */
const hasUri = (): boolean => new URLSearchParams(location.search).has('uri');

export const routes: Routes = [
  // Other sites send people here with the address of a post or an account: `/?uri=<address>`,
  // or Mastodon's `/authorize_interaction?uri=<address>`.
  { path: '', pathMatch: 'full', canMatch: [hasUri], title: 'Open', loadComponent: () => import('./pages/open').then((m) => m.OpenPage) },
  { path: 'authorize_interaction', title: 'Open', loadComponent: () => import('./pages/open').then((m) => m.OpenPage) },
  { path: '', title: 'Ministodon', loadComponent: () => import('./pages/home').then((m) => m.HomePage) },
  { path: 'sign-in', title: 'Sign in', loadComponent: () => import('./pages/sign-in').then((m) => m.SignInPage) },
  { path: 'account', title: 'Account', loadComponent: () => import('./pages/account').then((m) => m.AccountPage) },
  { path: 'admin', title: 'Admin', loadComponent: () => import('./pages/admin').then((m) => m.AdminPage) },
  { path: 'following', title: 'Following', loadComponent: () => import('./pages/following').then((m) => m.FollowingPage) },
  { path: 'notifications', title: 'Notifications', loadComponent: () => import('./pages/notifications').then((m) => m.NotificationsPage) },
  { path: 'messages', title: 'Messages', loadComponent: () => import('./pages/messages').then((m) => m.MessagesPage) },
  { path: 'messages/with', title: 'Messages', loadComponent: () => import('./pages/conversation').then((m) => m.ConversationPage) },
  { path: 'compose', title: 'New post', loadComponent: () => import('./pages/compose').then((m) => m.ComposePage) },
  { matcher: handle(false), loadComponent: () => import('./pages/profile').then((m) => m.ProfilePage) },
  { matcher: handle(true), loadComponent: () => import('./pages/post').then((m) => m.PostPage) },
  { path: '**', redirectTo: '' },
];
