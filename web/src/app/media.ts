/**
 * The server gives full addresses for its own media (`https://<domain>/media/...`). Loading
 * them from wherever this page was opened keeps pictures working when that is not the
 * domain: a migration rehearsal, or a test host.
 */
export function mediaSrc(url: string): string {
  try {
    const { pathname } = new URL(url);
    return pathname.startsWith('/media/') ? pathname : url;
  } catch {
    return url;
  }
}
