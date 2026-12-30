// Cast and crew, stored once (speed plan, data model step).
//
//   people        one row per person: TMDB person id, name, photo
//   title_people  who is in a title: title key, person, kind, role (character), order
//
// The title key is "<type>:<tmdbId>" for a title TMDB knows, so every copy of it (Hindi,
// Tamil, HD, the NAS file) shares one cast list; a title TMDB does not know uses its own
// content id. A local title whose NFO is locked keeps its own list under its content id,
// which the reader checks first. Replaced `content_people` (one row per person per copy:
// 1.65M rows, 170 MB + 33 MB index on the live data).
//
// TMDB w185 photos are stored as their file path ("/abc.jpg") and expanded when read.

import { askTitles, refuseTitleWrite, titlesByRust } from "@/content/titlesFromRust";
import { QueryTypes, Transaction } from "sequelize";
import { ContentMeta } from "@/models/ContentMeta";

export interface PersonEntry {
  kind: string; // cast | director | writer | creator
  name: string;
  role: string | null;
  order: number;
  tmdbPersonId: number | null;
  photo: string | null;
  /** TMDB's gender (0 not set, 1 female, 2 male, 3 non-binary); absent for NFO names. */
  gender?: number | null;
}

const TMDB_W185 = "https://image.tmdb.org/t/p/w185/";
const db = () => ContentMeta.sequelize!;

const packPhoto = (p: string | null) => (p && p.startsWith(TMDB_W185) ? p.slice(TMDB_W185.length - 1) : p);
export const unpackPhoto = (p: string | null) => (p && p.startsWith("/") ? `${TMDB_W185}${p.slice(1)}` : p);

// A known gender (1-3) wins; "TMDB has none" (0) only replaces "not asked yet" (NULL).
const GENDER_MERGE = "CASE WHEN excluded.gender > 0 THEN excluded.gender ELSE COALESCE(people.gender, excluded.gender) END";

/** The shared key of a title row: "<type>:<tmdbId>", or its content id when TMDB has none. */
export function titleKeyOf(row: { id: string; type: string; tmdbId?: number | null }): string {
  return row.tmdbId ? `${row.type === "series" ? "series" : "movie"}:${row.tmdbId}` : row.id;
}

/**
 * The TMDB person a name-only credit (from an NFO) refers to: only when the full name has at
 * least two words and exactly one TMDB person carries it. A one-word or shared name stays a
 * separate name-only person rather than a guess.
 */
async function uniqueTmdbPersonByName(name: string, transaction?: Transaction): Promise<number | null> {
  if (String(name).trim().split(/\s+/).length < 2) return null;
  const rows = (await db().query("SELECT id FROM people WHERE name = ? AND tmdbPersonId IS NOT NULL LIMIT 2", {
    replacements: [name], transaction, type: QueryTypes.SELECT,
  })) as any[];
  return rows.length === 1 ? Number(rows[0].id) : null;
}

/**
 * Folds name-only persons into the TMDB person of the same name when that name is unique
 * (the rule above): their credits move over, repeats are dropped, the name-only row goes.
 * Used once by the "merge-name-only-people" storage step and nightly by the integrity job.
 */
export async function mergeNameOnlyPeople(): Promise<number> {
  refuseTitleWrite("people");
  const q = (sql: string, r: any[] = []) => db().query(sql, { replacements: r, type: QueryTypes.SELECT }) as Promise<any[]>;
  const nameOnly = await q("SELECT id, name FROM people WHERE tmdbPersonId IS NULL");
  let merged = 0;
  for (const p of nameOnly) {
    const target = await uniqueTmdbPersonByName(p.name);
    if (!target) continue;
    await db().transaction(async (transaction) => {
      await db().query("UPDATE OR IGNORE title_people SET personId = ? WHERE personId = ?", { replacements: [target, p.id], transaction });
      await db().query("DELETE FROM title_people WHERE personId = ?", { replacements: [p.id], transaction });
      await db().query("DELETE FROM people WHERE id = ?", { replacements: [p.id], transaction });
    });
    merged++;
  }
  return merged;
}

/** Replaces the people of `titleKey` (one transaction when given). The same credits are left as they are (as tags.ts replaceTags). */
export async function storePeople(titleKey: string, people: PersonEntry[], transaction?: Transaction): Promise<void> {
  refuseTitleWrite("people");
  const q = (sql: string, replacements: any[] = [], select = false) =>
    db().query(sql, { replacements, transaction, ...(select ? { type: QueryTypes.SELECT } : {}) });
  if (!people.length) {
    await q("DELETE FROM title_people WHERE titleKey = ?", [titleKey]);
    return;
  }

  // Persons with a TMDB id: one row each, name and photo kept current.
  const withId = people.filter((p) => p.tmdbPersonId);
  const idOf = new Map<number, number>();
  for (let i = 0; i < withId.length; i += 200) {
    const slice = withId.slice(i, i + 200);
    await q(
      `INSERT INTO people (tmdbPersonId, name, photo, gender) VALUES ${slice.map(() => "(?, ?, ?, ?)").join(", ")}
       ON CONFLICT(tmdbPersonId) DO UPDATE SET name = excluded.name, photo = COALESCE(excluded.photo, people.photo),
         gender = ${GENDER_MERGE}`,
      slice.flatMap((p) => [p.tmdbPersonId, p.name, packPhoto(p.photo), p.gender ?? null]),
    );
    const rows = (await q(
      `SELECT id, tmdbPersonId FROM people WHERE tmdbPersonId IN (${slice.map(() => "?").join(", ")})`,
      slice.map((p) => p.tmdbPersonId),
      true,
    )) as any[];
    for (const r of rows) idOf.set(Number(r.tmdbPersonId), Number(r.id));
  }
  // Persons without one (names from an NFO): the TMDB person when the full name names exactly
  // one (no second row for someone TMDB already has), else the name-only person, else a new one.
  const byName = new Map<string, number>();
  for (const p of people.filter((x) => !x.tmdbPersonId)) {
    if (byName.has(p.name)) continue;
    const known = await uniqueTmdbPersonByName(p.name, transaction);
    if (known) { byName.set(p.name, known); continue; }
    const found = (await q("SELECT id FROM people WHERE tmdbPersonId IS NULL AND name = ? LIMIT 1", [p.name], true)) as any[];
    if (found.length) byName.set(p.name, Number(found[0].id));
    else {
      await q("INSERT INTO people (tmdbPersonId, name, photo) VALUES (NULL, ?, ?)", [p.name, packPhoto(p.photo)]);
      const [{ id }] = (await q("SELECT last_insert_rowid() AS id", [], true)) as any[];
      byName.set(p.name, Number(id));
    }
  }

  // Each (person, kind, role) once per title: the same actor listed twice is one credit. The
  // UNIQUE index from the "unique-credits" storage step refuses a repeat that slips through.
  const seen = new Set<string>();
  const links = people
    .map((p) => ({ p, personId: p.tmdbPersonId ? idOf.get(p.tmdbPersonId) : byName.get(p.name) }))
    .filter((x): x is { p: PersonEntry; personId: number } => !!x.personId)
    .filter(({ p, personId }) => {
      const key = `${personId}|${p.kind}|${p.role ?? ""}`;
      if (seen.has(key)) return false;
      seen.add(key);
      return true;
    });
  const stored = (await q("SELECT personId, kind, role, sortOrder FROM title_people WHERE titleKey = ? ORDER BY rowid", [titleKey], true)) as any[];
  const isSame = stored.length === links.length && links.every(({ p, personId }, i) => {
    const s = stored[i];
    return Number(s.personId) === personId && s.kind === p.kind && s.role === p.role && Number(s.sortOrder) === p.order;
  });
  if (isSame) return;
  if (stored.length) await q("DELETE FROM title_people WHERE titleKey = ?", [titleKey]);
  for (let i = 0; i < links.length; i += 150) {
    const slice = links.slice(i, i + 150);
    await q(
      `INSERT OR IGNORE INTO title_people (titleKey, personId, kind, role, sortOrder) VALUES ${slice.map(() => "(?, ?, ?, ?, ?)").join(", ")}`,
      slice.flatMap(({ p, personId }) => [titleKey, personId, p.kind, p.role, p.order]),
    );
  }
}

export interface PersonRow { id: number; kind: string; name: string; role: string | null; photo: string | null; tmdbPersonId: number | null }

/** People of the first key that has any, in order. */
export async function peopleOf(keys: string[]): Promise<PersonRow[]> {
  for (const key of [...new Set(keys)]) {
    const rows = (await db().query(
      `SELECT p.id, tp.kind, p.name, tp.role, p.photo, p.tmdbPersonId FROM title_people tp JOIN people p ON p.id = tp.personId
       WHERE tp.titleKey = ? ORDER BY tp.sortOrder`,
      { replacements: [key], type: QueryTypes.SELECT },
    )) as PersonRow[];
    if (rows.length) return rows.map((r) => ({ ...r, photo: unpackPhoto(r.photo) }));
  }
  return [];
}

const DETAILS_MAX_AGE_MS = 30 * 24 * 60 * 60 * 1000;

export interface PersonDetails {
  id: number;
  name: string;
  photo: string | null;
  tmdbPersonId: number | null;
  biography: string | null;
  knownFor: string | null;
  birthday: string | null;
  deathday: string | null;
  placeOfBirth: string | null;
}

/**
 * A person with their biography and the like: from the table, fetched from TMDB the first
 * time the page is opened and refreshed after 30 days (one TMDB call per person, not per
 * view). Null for an unknown id.
 */
export async function personDetails(id: number, fetchPerson: (tmdbId: number) => Promise<any | null>): Promise<PersonDetails | null> {
  if (titlesByRust()) return askTitles("person", { id });
  const q = (sql: string, r: any[]) => db().query(sql, { replacements: r, type: QueryTypes.SELECT }) as Promise<any[]>;
  const [row] = await q("SELECT * FROM people WHERE id = ?", [id]);
  if (!row) return null;
  const checked = row.detailsCheckedAt ? Date.parse(row.detailsCheckedAt) : 0;
  if (row.tmdbPersonId && (!checked || Date.now() - checked > DETAILS_MAX_AGE_MS)) {
    const t = await fetchPerson(Number(row.tmdbPersonId)).catch(() => null);
    if (t) {
      row.biography = t.biography; row.knownFor = t.knownFor; row.birthday = t.birthday;
      row.deathday = t.deathday; row.placeOfBirth = t.placeOfBirth;
      if (t.photo) row.photo = packPhoto(t.photo);
      if (t.gender !== null && t.gender !== undefined && (t.gender > 0 || row.gender === null)) row.gender = t.gender;
    }
    // Recorded only when TMDB answered: a network failure is tried again on the next open.
    if (t) await db().query(
      "UPDATE people SET biography = ?, knownFor = ?, birthday = ?, deathday = ?, placeOfBirth = ?, photo = ?, gender = ?, detailsCheckedAt = ? WHERE id = ?",
      { replacements: [row.biography ?? null, row.knownFor ?? null, row.birthday ?? null, row.deathday ?? null, row.placeOfBirth ?? null, row.photo ?? null, row.gender ?? null, new Date().toISOString(), id] },
    );
  }
  return {
    id: Number(row.id), name: row.name, photo: unpackPhoto(row.photo), tmdbPersonId: row.tmdbPersonId ?? null,
    biography: row.biography ?? null, knownFor: row.knownFor ?? null, birthday: row.birthday ?? null,
    deathday: row.deathday ?? null, placeOfBirth: row.placeOfBirth ?? null,
  };
}

/**
 * A person's titles in the catalog, one row per title (the card Discover shows for it), with
 * every way they worked on it (cast as "Ip Man", director, writer...). Titles only in TMDB are
 * not listed: the page shows what can be played.
 */
export interface PersonCredit {
  row: any;
  roles: { kind: string; role: string | null }[];
  /** They lead it: director, creator, or one of the first three billed cast members. */
  lead: boolean;
}

export async function personCredits(id: number): Promise<PersonCredit[]> {
  const q = (sql: string, r: any[] = []) => db().query(sql, { replacements: r, type: QueryTypes.SELECT }) as Promise<any[]>;
  const links = await q("SELECT titleKey, kind, role, sortOrder FROM title_people WHERE personId = ?", [id]);
  if (!links.length) return [];
  const rolesByKey = new Map<string, { kind: string; role: string | null }[]>();
  for (const l of links) {
    const list = rolesByKey.get(l.titleKey) ?? [];
    if (!list.some((x) => x.kind === l.kind && x.role === l.role)) list.push({ kind: l.kind, role: l.role });
    rolesByKey.set(l.titleKey, list);
  }
  const leadKeys = new Set(links.filter((l) => l.kind !== "writer" && (l.kind !== "cast" || Number(l.sortOrder) < 3)).map((l) => l.titleKey));
  // Keys are "<type>:<tmdbId>" or a content id; each becomes the card Discover shows (the
  // group's representative), preferring a representative row.
  const out = new Map<string, PersonCredit>();
  const keys = [...rolesByKey.keys()];
  const byTmdb = keys.filter((k) => /^(movie|series):\d+$/.test(k));
  const byId = keys.filter((k) => !/^(movie|series):\d+$/.test(k));
  const pickRep = async (rows: any[]) => {
    if (!rows.length) return null;
    const rep = rows.find((r) => r.isRepresentative) ?? rows[0];
    if (rep.isRepresentative || !rep.groupKey) return rep;
    const [g] = await q("SELECT * FROM content_meta WHERE groupKey = ? AND isRepresentative = 1 LIMIT 1", [rep.groupKey]);
    return g ?? rep;
  };
  for (let i = 0; i < byTmdb.length; i += 200) {
    const slice = byTmdb.slice(i, i + 200);
    const pairs = slice.map((k) => k.split(":"));
    const rows = await q(
      `SELECT * FROM content_meta WHERE ${pairs.map(() => "(type = ? AND tmdbId = ?)").join(" OR ")}`,
      pairs.flatMap(([t, n]) => [t, Number(n)]),
    );
    for (const k of slice) {
      const [t, n] = k.split(":");
      const rep = await pickRep(rows.filter((r) => r.type === t && Number(r.tmdbId) === Number(n)));
      if (rep && !out.has(rep.id)) out.set(rep.id, { row: rep, roles: rolesByKey.get(k)!, lead: leadKeys.has(k) });
      else if (rep) out.get(rep.id)!.roles.push(...rolesByKey.get(k)!);
    }
  }
  for (const k of byId) {
    const rows = await q("SELECT * FROM content_meta WHERE id = ?", [k]);
    const rep = await pickRep(rows);
    if (rep && !out.has(rep.id)) out.set(rep.id, { row: rep, roles: rolesByKey.get(k)!, lead: leadKeys.has(k) });
  }
  return [...out.values()].sort((a, b) => (Number(b.row.year) || 0) - (Number(a.row.year) || 0) || String(a.row.name).localeCompare(String(b.row.name)));
}

/** How many people `titleKey` has. */
export async function peopleCount(titleKey: string): Promise<number> {
  const [{ n }] = (await db().query("SELECT count(*) AS n FROM title_people WHERE titleKey = ?", {
    replacements: [titleKey],
    type: QueryTypes.SELECT,
  })) as any[];
  return Number(n) || 0;
}

/** Nightly: lists of titles no longer in the catalog, then persons in no list. */
export async function tidyPeople(): Promise<string> {
  refuseTitleWrite("people");
  await db().query(`
    DELETE FROM title_people WHERE titleKey NOT IN (
      SELECT id FROM content_meta
      UNION SELECT type || ':' || tmdbId FROM content_meta WHERE tmdbId IS NOT NULL)`);
  const [{ a }] = (await db().query("SELECT changes() AS a", { type: QueryTypes.SELECT })) as any[];
  await db().query("DELETE FROM people WHERE id NOT IN (SELECT personId FROM title_people)");
  const [{ b }] = (await db().query("SELECT changes() AS b", { type: QueryTypes.SELECT })) as any[];
  return `${a} title lists and ${b} persons no longer used removed`;
}

// ---- Gender fill (content/peopleGender.ts) -------------------------------------------------

/**
 * Titles (TMDB keys "movie:<id>" / "series:<id>") with people whose gender was never asked,
 * the ones with most such people first.
 */
export async function titlesNeedingGender(limit: number): Promise<{ titleKey: string; people: number }[]> {
  const rows = (await db().query(
    `SELECT tp.titleKey AS titleKey, COUNT(*) AS people FROM title_people tp JOIN people p ON p.id = tp.personId
     WHERE p.gender IS NULL AND p.tmdbPersonId IS NOT NULL AND (tp.titleKey LIKE 'movie:%' OR tp.titleKey LIKE 'series:%')
     GROUP BY tp.titleKey ORDER BY people DESC LIMIT ?`,
    { replacements: [limit], type: QueryTypes.SELECT },
  )) as any[];
  return rows.map((r) => ({ titleKey: String(r.titleKey), people: Number(r.people) }));
}

/** People whose gender was never asked, and those that have one. */
export async function genderCounts(): Promise<{ unknown: number; known: number }> {
  const [r] = (await db().query(
    "SELECT SUM(gender IS NULL AND tmdbPersonId IS NOT NULL) AS unknown, SUM(gender > 0) AS known FROM people",
    { type: QueryTypes.SELECT },
  )) as any[];
  return { unknown: Number(r?.unknown) || 0, known: Number(r?.known) || 0 };
}

/**
 * Stores what TMDB said about a title's people (by TMDB person id), then marks the title's
 * people it did not mention as "TMDB has none" (0), so the title is not asked again. A known
 * gender is never replaced by 0. Returns how many people got a known gender.
 */
export async function storeTitleGenders(titleKey: string, genders: Map<number, number>): Promise<number> {
  refuseTitleWrite("people");
  let known = 0;
  await db().transaction(async (transaction) => {
    const entries = [...genders.entries()];
    for (let i = 0; i < entries.length; i += 200) {
      const slice = entries.slice(i, i + 200);
      await db().query(
        `UPDATE people SET gender = CASE tmdbPersonId ${slice.map(() => "WHEN ? THEN ?").join(" ")} END
         WHERE tmdbPersonId IN (${slice.map(() => "?").join(", ")})
           AND (gender IS NULL OR (gender = 0 AND CASE tmdbPersonId ${slice.map(() => "WHEN ? THEN ?").join(" ")} END > 0))`,
        {
          replacements: [
            ...slice.flatMap(([id, g]) => [id, g]),
            ...slice.map(([id]) => id),
            ...slice.flatMap(([id, g]) => [id, g]),
          ],
          transaction,
        },
      );
      known += slice.filter(([, g]) => g > 0).length;
    }
    await db().query(
      "UPDATE people SET gender = 0 WHERE gender IS NULL AND id IN (SELECT personId FROM title_people WHERE titleKey = ?)",
      { replacements: [titleKey], transaction },
    );
  });
  return known;
}

/** Every known gender (1-3) by person row id, for the People tab (content/peopleSearch.ts). */
export async function readGenders(): Promise<{ id: number; gender: number }[]> {
  const rows = (await db().query("SELECT id, gender FROM people WHERE gender > 0", { type: QueryTypes.SELECT })) as any[];
  return rows.map((r) => ({ id: Number(r.id), gender: Number(r.gender) }));
}

/** Titles each person directed, created and wrote, by person row id (crew rows only: small). */
export async function readRoleCounts(): Promise<{ id: number; directed: number; created: number; wrote: number }[]> {
  const rows = (await db().query(
    `SELECT personId AS id, COUNT(DISTINCT CASE WHEN kind = 'director' THEN titleKey END) AS d,
       COUNT(DISTINCT CASE WHEN kind = 'creator' THEN titleKey END) AS c, COUNT(DISTINCT CASE WHEN kind = 'writer' THEN titleKey END) AS w
     FROM title_people WHERE kind != 'cast' GROUP BY personId`,
    { type: QueryTypes.SELECT },
  )) as any[];
  return rows.map((r) => ({ id: Number(r.id), directed: Number(r.d), created: Number(r.c), wrote: Number(r.w) }));
}

/**
 * The people of these titles (content ids, "movie_123"), with how many of them each is in:
 * directors, creators and the first 10 billed cast. For the Cast tab's per-viewer order.
 */
export async function peopleOfTitles(contentIds: string[]): Promise<Map<number, number>> {
  const ids = [...new Set(contentIds)].slice(0, 400);
  const out = new Map<number, number>();
  if (!ids.length) return out;
  const rows = (await db().query(
    `SELECT tp.personId AS id, COUNT(DISTINCT tp.titleKey) AS n FROM title_people tp
     WHERE tp.titleKey IN (
       SELECT CASE WHEN tmdbId IS NOT NULL THEN (CASE WHEN type = 'series' THEN 'series:' ELSE 'movie:' END) || tmdbId ELSE id END
       FROM content_meta WHERE id IN (${ids.map(() => "?").join(", ")}))
       AND (tp.kind IN ('director', 'creator') OR (tp.kind = 'cast' AND tp.sortOrder < 10))
     GROUP BY tp.personId`,
    { replacements: ids, type: QueryTypes.SELECT },
  )) as any[];
  for (const r of rows) out.set(Number(r.id), Number(r.n));
  return out;
}
