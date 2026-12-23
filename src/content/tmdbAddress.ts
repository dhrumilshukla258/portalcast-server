// Where TMDB is. PORTALCAST_TEST_TMDB is for the rehearsals of both programs (rust/tests/both) only: a stand-in on this
// machine. Any other address ends the start, so that no setting can send the TMDB key elsewhere.
// rust/crates/net/src/tmdb_http.rs `site_of` has the same rule for the front door.

const TMDB = "https://api.themoviedb.org/3";

/** `given`: the variable. The error says what is wrong without repeating it. */
export function tmdbAddress(given: string | undefined): string {
  if (!given) return TMDB;
  const url = URL.canParse(given) ? new URL(given) : null;
  const isHere = url?.hostname === "127.0.0.1" || url?.hostname === "[::1]";
  if (!url || !isHere || url.protocol !== "http:" || url.username || url.password || url.search || url.hash) {
    throw new Error("PORTALCAST_TEST_TMDB is for tests: it may only be http://127.0.0.1:<port> or http://[::1]:<port>");
  }
  return url.href.replace(/\/+$/, "");
}
