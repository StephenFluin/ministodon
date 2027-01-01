/**
 * The server gives full addresses for its own media (`https://<domain>/media/...`) and the pictures it passes on. Loading
 * them from wherever this page was opened keeps pictures working when that is not the
 * domain: a migration rehearsal, or a test host.
 */
export function mediaSrc(url: string): string {
  try {
    const { pathname, search } = new URL(url);
    return pathname.startsWith('/media/') ? pathname : pathname === '/proxy/media' ? pathname + search : url;
  } catch {
    return url;
  }
}
