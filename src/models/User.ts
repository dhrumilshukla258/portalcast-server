import { Table, Column, Model, DataType, PrimaryKey, AutoIncrement, Unique, Default } from "sequelize-typescript";

@Table({
    tableName: "users",
    timestamps: true,
})
export class User extends Model {
    @PrimaryKey
    @AutoIncrement
    @Column(DataType.INTEGER)
    declare id: number;

    @Unique
    @Column(DataType.STRING)
    declare email: string;

    @Column(DataType.STRING)
    declare name: string;

    @Default("user")
    @Column(DataType.STRING)
    declare role: string; // 'admin' | 'user'

    @Default(true)
    @Column(DataType.BOOLEAN)
    declare isActive: boolean;

    @Column(DataType.JSON)
    declare preferences?: {
        preferredContentType?: "movie" | "series" | "tv";
        favorites?: string[];
        recentChannels?: string[];
        videoFitMode?: string;
        lastSelectedCategory?: Record<string, string>;
        lastSelectedCategoryTitle?: Record<string, string>;
        lastSelectedTvGroup?: Record<string, string>;
        lastSelectedTvChannel?: Record<string, string>;
        recentCategories?: Record<string, string[]>;
        pinnedCategories?: Record<string, string[]>;
        categoryOrder?: Record<string, string[]>;
        recentSearches?: string[];
        /** The Sports page's leagues (sporting-events.org slugs, content/sports.ts CATALOGUE). */
        sportsLeagues?: string[];
        /** "Not interested": titles kept off this user's Home rows (content/notInterested.ts). */
        hiddenTitles?: string[];
        /** The look picked in any client: "classic" | "minimal" | "console" (routes/account/user.ts). */
        theme?: string;
    };

    @Column(DataType.STRING)
    declare passwordHash?: string;

    @Column(DataType.STRING)
    declare salt?: string;

    @Column(DataType.STRING)
    declare avatarUrl?: string;

    @Column(DataType.STRING)
    declare resetToken?: string;

    @Column(DataType.DATE)
    declare resetTokenExpires?: Date;

    @Column(DataType.DATE)
    declare lastLogin?: Date;

    // Per-user OpenSubtitles account link. Search uses the shared server-wide
    // API key regardless, but downloads are quota-limited per OpenSubtitles
    // account (20/day free tier, up to 1000/day VIP) — linking lets each app
    // user draw from their own quota instead of everyone sharing one. The
    // password must be recoverable (not just hashed) since OpenSubtitles has
    // no refresh-token flow — only re-login with the original credentials
    // when the 24h JWT expires. See src/auth/crypto.ts / src/content/opensubtitles.ts.
    @Column(DataType.STRING)
    declare openSubtitlesUsername?: string;

    @Column(DataType.TEXT)
    declare openSubtitlesPasswordEnc?: string;

    /** The user's own OpenSubtitles consumer API key (encrypted); optional. Lets search and
     *  downloads work, on their own quota, even when the server has no OPENSUBTITLES_API_KEY. */
    @Column(DataType.TEXT)
    declare openSubtitlesApiKeyEnc?: string;

    /** The user's own SubDL API key (encrypted); optional, same idea as above. */
    @Column(DataType.TEXT)
    declare subdlApiKeyEnc?: string;

    /** The Jellyfin user this account signs in as ("Sign in with Jellyfin", content/library/jellyfin.ts). */
    @Column(DataType.STRING)
    declare jellyfinUserId?: string | null;

    /** That user's own Jellyfin access token (encrypted): direct streams from Jellyfin use it. */
    @Column(DataType.TEXT)
    declare jellyfinTokenEnc?: string | null;

    /** When all of this account's sign-ins were ended (a new password, an admin): older access tokens count no more (auth/accessToken.ts). */
    @Column(DataType.DATE)
    declare signInsEndedAt?: Date | null;
}
