import { withArtUrls } from "@/content/library/art";
import { withVersionLabels } from "@/content/versionLabel";
import { isLocalTitleId, localSeasons, localEpisodes, localSeriesPage, localSeriesCategory } from "@/content/library/catalog";
import { LOCAL_CATEGORY } from "@/content/metaEnrichment";
import { ServerRoute } from "@hapi/hapi";
import { withVideoInfo } from "@/content/mediaInfo";
import {
  writeJSON,
  readChannels,
  writeChannels,
  readGenres,
  writeGenres,
  upsertGenres,
} from "@/infra/storage";
import { initialConfig, isPortal, seriesFlag } from "@/config/server";
import { serverManager } from "@/serverManager";
import axios from "axios";
import { ConfigProfile } from "@/models/ConfigProfile";
import { ContentCache } from "@/models/ContentCache";
import { peekCategoryList, putCategoryList } from "@/content/categoryLists";
import { stalkerApi } from "@/providers/stalker";
import { Readable } from "stream";
import { XtreamCache } from "@/models/XtreamCache";
import { ContentOverride } from "@/models/ContentOverride";
import { warmVodCache, warmSeriesCache, warmSeriesInfoCache, cleanupGenres, catchupScan, xtreamCache, getOrRefreshVodStreams, getOrRefreshSeriesList, invalidateSeriesSourceCache, isNativeSeriesSource } from "@/services/xtreamCache";
import { logger } from "@/infra/logger";
import { categoryListedUnder } from "@/content/discoverIndex";
import { authCheck } from "@/auth/jwt";
import { mintStreamToken, proxyUrlFor, streamTokenFromRequest } from "@/services/StreamTokens";
import {
  applyGenreOverrides,
  categoryHolds,
  applyChannelOverrides,
  applyPortalItemOverrides,
  getHiddenGenreIds,
} from "@/content/overrides";
import { mintDownloadToken, DownloadPayload } from "@/services/downloadTokens";
import crypto from "crypto";
import { getEpgCache, fetchAndCacheEpg } from "@/content/epg";
import { refuseListWrite } from "@/content/listsFromRust";
import { getPublicOrigin } from "@/infra/publicUrl";
import { keptByFrontDoor } from "@/infra/titleCalls";
import { channelLogoPath, proxiedLogoPath, proxiedImageUrl } from "@/providers/portalAssets";
import { rememberSeasonNumbers, withTmdbEpisodes } from "@/content/tmdbEpisodes";
import { fetchMovieMeta, fetchTVMeta } from "@/content/tmdb";
import { searchSubtitles, resolveSubtitleDownloadUrl } from "@/content/opensubtitles";
import { askTitle, nothingFound, otherProfiles, stillOurs, titleIsGone } from "./openTitle";
import {
  stripUpstreamFields,
  streamUserLabel,
  CACHE_DURATION_MS,
  resolveStalkerUrl,
  resolveHlsSegmentUrls,
  streamHlsSegments,
  enrichArtworkFromTmdb,
  getActiveProfileId,
  generateCacheKey,
  mapChannel,
  filterBySearch, detailCacheKey, keptDetail, servesDetail, rebaseOrigin, DETAIL_CACHE_MS
} from "./shared";
import { allPage } from "@/content/catalog/all";
import { profileKey } from "@/config/profileSlots";
export const seriesRoutes: ServerRoute[] = [
  {
    method: "GET",
    path: "/api/v2/series",
    handler: async (request, h) => {
      try {
        const profileId = (await getActiveProfileId()) || 0;
        const query = request.query as any;
        let {
          category = 0,
          movieId = 0,
          seasonId = 0,
          episodeId = 0,
          page = 1,
          search = "",
          sort,
          // Optional: the season's number, when the client knows it (else remembered from
          // the season list it fetched, see content/tmdbEpisodes.ts).
          seasonNumber = 0,
          ...others
        } = query;

        // Local library shows ("L<id>", content/library/catalog.ts): list, seasons, episodes.
        if (isLocalTitleId(movieId)) {
          if (!Number(seasonId) && !String(seasonId).startsWith("L")) {
            const seasons = await localSeasons(String(movieId));
            rememberSeasonNumbers(seasons.data);
            const origin = getPublicOrigin(request);
            return { ...seasons, data: seasons.data.map((d: any) => withArtUrls(d, origin)) };
          }
          const eps = await localEpisodes(String(movieId), String(seasonId), Number(page) || 1);
          const m = /S(\d+)$/.exec(String(seasonId));
          eps.data = await withTmdbEpisodes(eps.data, movieId, seasonId, m ? Number(m[1]) : seasonNumber, getPublicOrigin(request));
          eps.data = eps.data.map((d: any) => withArtUrls(d, getPublicOrigin(request)));
          return eps;
        }
        if (String(category) === LOCAL_CATEGORY && !Number(movieId)) {
          const pageData = await localSeriesPage(Number(page) || 1, String(search || ""));
          pageData.data = await enrichArtworkFromTmdb(pageData.data, "series", getPublicOrigin(request));
          return pageData;
        }

        if (category == 0 && movieId == 0) {
          return h.redirect("/api/v2/series-groups");
        }

        if (Number(movieId) !== 0 && otherProfiles(movieId, seasonId, episodeId)) return nothingFound(page);

        // Discover's item-open flow (App.tsx openDiscoverItem) doesn't know which
        // real category a title lives in, so it always requests category="*" alongside
        // a specific movieId. The movieId===0 fast path below explicitly doesn't cover
        // this case, so without this resolution it falls all the way through to the
        // live-provider call further down with category="*" — the exact "dozens of
        // sequential HTTP round-trips" scan the comment there warns never completes
        // under load. Resolve the real category from the already-warmed per-category
        // cache first so a Discover click hits the same fast, cached path any other
        // series lookup does.
        if (Number(movieId) !== 0 && String(category) === "*") {
          const genres = await readGenres("series", profileId);
          for (const g of genres) {
            if (!g.id || g.id === "*") continue;
            const cached = await xtreamCache.get<any[]>(`series_list_${g.id}`);
            if (cached?.some((s: any) => String(s.series_id) === String(movieId))) {
              category = g.id;
              break;
            }
          }
        }

        const cacheKey = generateCacheKey("series", query);
        const itemsPerApiPage = 14;
        const startApiPage = Number(page);
        // On the way out: a season list has its season numbers remembered; an episode list
        // (a season is selected) is filled from TMDB (stills, descriptions, runtimes) and
        // carries each episode's measured video quality (content/mediaInfo.ts).
        const withEpisodeVideo = async (resp: any) => {
          if (!resp || !Array.isArray(resp.data)) return resp;
          if (Number(movieId) !== 0 && !seasonId) { rememberSeasonNumbers(resp.data); return resp; }
          if (!seasonId) return resp;
          const episodes = await withTmdbEpisodes(resp.data, movieId, seasonId, seasonNumber, getPublicOrigin(request));
          return { ...resp, data: await withVideoInfo(episodes, profileId, "episode", (e: any) => e.id) };
        };
        const getSeriesCache = (catId: string) =>
          xtreamCache.get<any[]>(`series_list_${catId}`).then((v) => v ?? []);

        // Prepared category list in memory (content/categoryLists.ts): a page is a slice.
        const categorySlot = `${profileId}:series:${category}`;
        const categoryListKey = `series_list_${category}`;
        const pageFromList = async (list: any[]) => {
          const offset = (startApiPage - 1) * itemsPerApiPage;
          const pageData = list.slice(offset, offset + itemsPerApiPage);
          return {
            success: true,
            page: Number(page),
            pageAtaTime: 1,
            total_items: list.length,
            actual_length: itemsPerApiPage,
            total_loaded: pageData.length,
            data: await enrichArtworkFromTmdb(pageData, "series", getPublicOrigin(request)),
            errors: false,
            isPortal: isPortal(),
          };
        };
        if (!search && Number(movieId) === 0 && String(category) !== "*" && !String(category).startsWith("vcat_")) {
          const prepared = peekCategoryList(categorySlot, categoryListKey);
          if (prepared) return pageFromList(prepared);
        }

        // ContentCache check — skip if searching or drilling into a specific item
        if (!search && Number(movieId) === 0) {
          const cachedRecord = await ContentCache.findOne({ where: { profileId, cacheKey } });
          if (cachedRecord && new Date() < cachedRecord.expiresAt) {
            return withEpisodeVideo(cachedRecord.response);
          }
        }
        // A detail answer (seasons, episodes, a movie's files): kept 24 h (shared.ts detailCacheKey).
        const detailKey = detailCacheKey("series", { movieId, seasonId, episodeId, page, search });
        if (detailKey) {
          const kept = await ContentCache.findOne({ where: { profileId, cacheKey: detailKey } });
          if (kept && new Date() < kept.expiresAt && servesDetail(kept.response, seasonId)) {
            return withEpisodeVideo(rebaseOrigin(kept.response, getPublicOrigin(request)));
          }
        }

        // Virtual categories — serve from xtreamCache overrides
        if (String(category).startsWith("vcat_") && Number(movieId) === 0) {
          const movedIn = await ContentOverride.findAll({
            where: { item_type: "series", target_category_id: String(category) },
            raw: true,
          });
          const allItems: any[] = [];
          for (const ov of movedIn) {
            if (ov.hidden || !ov.original_category_id) continue;
            const itemId = ov.item_key.replace("series_", "");
            const srcItems = (await xtreamCache.get<any[]>(`series_list_${ov.original_category_id}`)) ?? [];
            const srcItem = srcItems.find((i: any) => String(i.series_id) === itemId);
            if (!srcItem) continue;
            allItems.push({ ...srcItem, id: itemId, name: ov.display_name ?? srcItem.name, [seriesFlag()]: 1 });
          }
          const offset = (startApiPage - 1) * itemsPerApiPage;
          const pageData = allItems.slice(offset, offset + itemsPerApiPage).map((s: any) => ({
            ...s,
            screenshot_uri: s.screenshot_uri || s.cover || "",
            description: s.description || s.plot || "",
            actors: s.actors || s.cast || "",
            genres_str: s.genres_str || s.genre || "",
          }));
          return h.response({
            success: true,
            page: Number(page),
            pageAtaTime: 1,
            total_items: allItems.length,
            actual_length: itemsPerApiPage,
            total_loaded: pageData.length,
            // As every other list: without the provider's addresses (shared.ts stripUpstreamFields).
            data: await enrichArtworkFromTmdb(pageData, "series", getPublicOrigin(request)),
            errors: false,
            isPortal: isPortal(),
          });
        }

        const isNativeSeries = await isNativeSeriesSource();

        // Prefer already-warmed DB data over a live portal call for category browsing —
        // same getOrRefreshSeriesList() the Xtream player API uses, so both surfaces get
        // identical staleness/refresh behavior instead of the web UI trusting stale rows forever.
        //
        // category === "*" ("All Series") is special: the warm cycle deliberately skips
        // "*" as a category (it only warms real genre IDs), so treating it like any other
        // category ID here would mean a real cache miss — triggering a full from-scratch
        // portal pagination scan across every page of every series category. On a Stalker
        // portal that's dozens of sequential HTTP round-trips, slow enough to time out the
        // client and, worse, prone to getting rate-limited (429) by the portal itself. But
        // every item "All Series" would return is already sitting in the per-category DB
        // cache from the regular warm cycle — so build it by unioning those instead of ever
        // touching the portal, the same way the Xtream player API already does for its
        // no-category-id "all" request in protocol.ts.
        if (Number(movieId) === 0 && String(category) === "*") {
          // In-memory union, rebuilt only when a category list or an override changed (see
          // content/catalogUnion.ts); a page is O(page) instead of re-reading every category.
          const list = await allPage("series", profileId, search ? String(search) : undefined);
          if (list) {
            const offset = (startApiPage - 1) * itemsPerApiPage;
            const pageData = list.page(offset, itemsPerApiPage).map((s: any) => ({
              ...s,
              id: String(s.series_id),
              [seriesFlag()]: 1,
              screenshot_uri: s.screenshot_uri || s.cover || "",
              description: s.description || s.plot || "",
              actors: s.actors || s.cast || "",
              genres_str: s.genres_str || s.genre || "",
            }));
            // Search results carry the version picker's label (content/versionLabel.ts).
            const labelled = search ? await withVersionLabels(pageData, "series", profileId) : pageData;
            const responsePayload = {
              success: true,
              page: Number(page),
              pageAtaTime: 1,
              total_items: list.length,
              actual_length: itemsPerApiPage,
              total_loaded: pageData.length,
              data: await enrichArtworkFromTmdb(labelled, "series", getPublicOrigin(request)),
              errors: false,
              isPortal: isPortal(),
            };
            // No ContentCache write: the union lives in memory, a page is O(page).
            return responsePayload;
          }
        }

        if (Number(movieId) === 0) {
          // getOrRefreshSeriesList() does a live full portal fetch on a cache
          // miss — fine for normal browsing, but search must never touch the
          // portal, so it reads whatever is already warmed and nothing more.
          const cachedSeries = search
            ? await xtreamCache.get<any[]>(`series_list_${category}`)
            : await getOrRefreshSeriesList(String(category));
          if (cachedSeries && cachedSeries.length > 0) {
            // Existing cached series entries already carry rich data under Xtream-shaped
            // field names (cover/plot/cast/genre) — map them to what the web UI expects
            // instead of requiring every cache entry to be rebuilt from the portal.
            const allNormalized = filterBySearch(cachedSeries, search, `series:${category}`)
              .map((s: any) => ({
                ...s,
                id: String(s.series_id),
                [seriesFlag()]: 1,
                screenshot_uri: s.screenshot_uri || s.cover || "",
                description: s.description || s.plot || "",
                actors: s.actors || s.cast || "",
                genres_str: s.genres_str || s.genre || "",
              }));
            const allOverridden = await applyPortalItemOverrides(allNormalized, "series", String(category), getSeriesCache, { searching: !!search });
            if (!search) putCategoryList(categorySlot, categoryListKey, allOverridden);
            return pageFromList(allOverridden);
          }

          // Browsing/search never talks to the portal directly — only actual
          // stream playback is allowed to reach it. If nothing is cached yet
          // for this category, return an empty page instead of falling
          // through to a live portal call below.
          if (search) {
            return {
              success: true,
              page: Number(page),
              pageAtaTime: 1,
              total_items: 0,
              actual_length: itemsPerApiPage,
              total_loaded: 0,
              data: [],
              errors: false,
              isPortal: isPortal(),
            };
          }
        }

        const sortParam = sort === "alphabetic" ? "name" : "added";
        const portalCategory = String(category).startsWith("vcat_") ? "*" : category;
        const { res, slot, gone } = await askTitle((category) => isNativeSeries
          ? serverManager.getProvider().getSeries({ category, page: Number(page), movieId, seasonId, episodeId, search, token: query.token, sort: sortParam, ...others })
          : serverManager.getProvider().getMovies({ category, page: Number(page), movieId, seasonId, episodeId, search, token: query.token, sort: sortParam }),
          portalCategory, Number(movieId) !== 0 && !seasonId && !search && Number(page) === 1);

        if (res?.js?.data && Array.isArray(res.js.data)) {
          res.js.data = res.js.data.map((item: any) => {
            const isEpisode = !!seasonId || !!item.series_number || item.is_episode;
            return { ...item, is_episode: isEpisode ? 1 : item.is_episode };
          });
        }

        const rawData = res?.js?.data ?? [];
        let firstPageData = Number(movieId) === 0
          ? (isNativeSeries
              ? rawData.map((item: any) => ({ ...item, [seriesFlag()]: 1 }))
              : rawData.filter((item: any) => item[seriesFlag()] == 1))
          : rawData;

        // For episode-level requests refresh cmd via create_link — mirrors the
        // same block in movies.ts. Without this, episode items keep whatever
        // raw `cmd` the portal listing returned, which for season-pack-style
        // portals (every episode sharing the same catalog `id`, only
        // `series_number` distinguishing them) can be blank or identical
        // across episodes. The webui then calls /api/v2/movie-link with no
        // `cmd`, and the resolvedCmd fallback in getSeriesLink/getMovieLink
        // uses the bare `id` — identical for every episode in the pack — so
        // different episodes end up serving the same file.
        if (Number(episodeId) > 0) {
          for (const item of firstPageData as any[]) {
            try {
              const link = isNativeSeries
                ? await serverManager.getProvider().getSeriesLink({
                    series: String(item.series_number ?? "0"),
                    id: Number(item.id),
                    download: 0,
                  })
                : await serverManager.getProvider().getMovieLink({
                    series: item.series_number ?? "0",
                    id: Number(item.id),
                    download: 0,
                  });
              const freshCmd = link?.js?.cmd;
              if (freshCmd && typeof freshCmd === "string") {
                item.cmd = freshCmd.startsWith("ffrt ") ? freshCmd.slice(5) : freshCmd;
              }
            } catch (err) {
              logger.error(`[episode link] failed for id=${item.id}: ${err}`);
            }
          }
        }

        // The portal has this title no more: it is hidden from Discover, search and its category,
        // beside the answer. Watch progress is kept (openTitle.ts).
        if (gone) titleIsGone(`series_${movieId}`, String(category), profileId, slot);

        const portalTotal = res?.js?.total_items ?? 0;
        const ratio = isNativeSeries ? 1 : (rawData.length > 0 ? firstPageData.length / rawData.length : 1);
        const actualTotalItems = Number(movieId) === 0 ? Math.ceil(portalTotal * ratio) : portalTotal;

        const overriddenSeriesData = Number(movieId) === 0
          ? await applyPortalItemOverrides(firstPageData, "series", String(category), getSeriesCache)
          : firstPageData;

        const responsePayload = {
          success: true,
          page: Number(page),
          pageAtaTime: 1,
          total_items: actualTotalItems,
          actual_length: itemsPerApiPage,
          total_loaded: firstPageData.length,
          // Episode items are not put through the per-item TMDB *series* search: "Episode 6.
          // The Kim Cup" is not a show, and the search either found nothing or a wrong
          // show's poster. They get their art from withTmdbEpisodes above instead.
          data: seasonId
            ? overriddenSeriesData.map((item: any) => ({
                ...stripUpstreamFields(item, getPublicOrigin(request)),
                screenshot_uri: proxiedImageUrl(item.screenshot_uri, getPublicOrigin(request)),
              }))
            : await enrichArtworkFromTmdb(overriddenSeriesData, "series", getPublicOrigin(request)),
          errors: false,
          isPortal: isPortal(),
        };

        // Never cache an empty page: right after a profile switch or restart the per-category
        // warm hasn't run yet, and caching that empty "All" page hid the whole catalog from
        // every client for CACHE_DURATION_MS (found 2026-10-18).
        if (!search && res?.js && firstPageData.length > 0 && (await stillOurs(profileId, slot)) && !(await keptByFrontDoor(profileId, detailKey))) {
          await ContentCache.upsert(
            detailKey
              ? { profileId, cacheKey: detailKey, response: keptDetail(getPublicOrigin(request), responsePayload, seasonId), expiresAt: new Date(Date.now() + DETAIL_CACHE_MS) }
              : { profileId, cacheKey, response: responsePayload, expiresAt: new Date(Date.now() + CACHE_DURATION_MS) },
          );
        }

        return withEpisodeVideo(responsePayload);
      } catch (err) {
        logger.error({ err }, "error");
        return h
          .response({ success: false, error: "Failed to retrieve series." })
          .code(500);
      }
    },
  },
  {
    method: "GET",
    path: "/api/v2/refresh-series-groups",
    handler: async (request, h) => {
      try {
        refuseListWrite("series categories"); // before the provider is asked
        const profileId = await getActiveProfileId();

        // Try native series API first (Type 2 portal)
        const nativeGroups = await serverManager.getProvider().getSeriesGroups();
        if (!Array.isArray(nativeGroups?.js)) {
          // A page, nothing, `false`: it says nothing of the portal's series. What is known of them stays; nothing known is "vod" everywhere.
          logger.warn("[series-groups] the portal gave no list: its way of keeping series stays as it was");
          if (!(await isNativeSeriesSource())) warmVodCache().catch((e) => logger.error({ err: e }, "[warm-xtream-vod]"));
          return await readGenres("series", profileId);
        }
        const nativeCats = nativeGroups.js.filter(
          (ch: any) => initialConfig.playCensored || ch.censored != 1,
        );

        if (nativeCats.length > 0) {
          await upsertGenres(nativeCats, "series", profileId);
          await XtreamCache.upsert({ key: profileKey("portal_series_source"), value: JSON.stringify("native"), expiresAt: new Date(Date.now() + 30 * 24 * 60 * 60 * 1000) });
          invalidateSeriesSourceCache(); // else warmSeriesCache below may read the 5 s memo of the old mode
          await xtreamCache.delete("series_cats");
          warmSeriesCache().catch((e) => logger.error({ err: e }, "[warm-xtream-series]"));
          return nativeCats;
        }

        // Portal A — series are mixed into VOD with is_series flag.
        // Don't pre-populate series genres here; warmVodCache will scan each
        // VOD category and call upsertGenre("series") for any that contain series.
        await XtreamCache.upsert({ key: profileKey("portal_series_source"), value: JSON.stringify("vod"), expiresAt: new Date(Date.now() + 30 * 24 * 60 * 60 * 1000) });
        invalidateSeriesSourceCache();
        await xtreamCache.delete("series_cats");
        warmVodCache().catch((e) => logger.error({ err: e }, "[warm-xtream-vod]"));
        return await readGenres("series", profileId);
      } catch (err) {
        logger.error({ err }, "error");
        return h
          .response({
            success: false,
            error: "Failed to refresh series groups.",
          })
          .code(500);
      }
    },
  },
  {
    method: "GET",
    path: "/api/v2/series-groups",
    handler: async (request, h) => {
      try {
        const profileId = await getActiveProfileId();
        const channels = await readGenres("series", profileId);
        if (channels.length === 0) {
          return h.redirect("/api/v2/refresh-series-groups");
        }
        // Local library (content/library): "My Library" first, when it has shows.
        const local = await localSeriesCategory();
        // The provider's categories, less those the admin says hold only the other type
        // (Admin › Content manager, per profile; discoverIndex categoryListedUnder).
        const holds = await categoryHolds(profileId ?? null);
        const provider = (await applyGenreOverrides(channels, "series")).filter((g: any) => categoryListedUnder("series", holds.get(String(g.id))));
        const groups = [...(local ? [local] : []), ...provider];
        return {
          success: true,
          page: Number(1),
          pageAtaTime: Number(1),
          total_items: groups.length,
          actual_length: groups.length,
          total_loaded: groups.length,
          data: groups,
          errors: false,
          isPortal: isPortal(),
        };
      } catch (err) {
        logger.error({ err }, "error");
        return h
          .response({
            success: false,
            error: "Failed to retrieve series groups.",
          })
          .code(500);
      }
    },
  },

];
