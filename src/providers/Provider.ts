import {
  ArrayData,
  Channel,
  Data,
  EPG_List,
  Genre,
  MoviesApiParams,
  Program,
  Programs,
  Video,
} from "@/types/domain";

export interface IProvider {
  /** The guide is answered from memory (M3U's XMLTV): the guide fetch needs no pacing. */
  readonly localGuide?: boolean;
  getToken(refreshToken: boolean): Promise<string | null>;
  clearCache(): void;
  /** Another client takes its place: nothing of its own goes on. */
  close?(): void;
  getExpiry(): Promise<string | null>;
  isIdle(thresholdMs?: number): boolean | Promise<boolean>;

  getChannelGroups(): Promise<Data<Genre[]>>;
  getChannels(): Promise<Data<Programs<Channel>>>;
  getChannelLink(cmd: string, startTime?: number, endTime?: number): Promise<Data<Program>>;
  getEPG(channelId: string, date?: string): Promise<ArrayData<EPG_List>>;

  getMoviesGroups(): Promise<Data<Genre[]>>;
  getMovies(params: MoviesApiParams): Promise<Data<Programs<Video>>>;
  getMovieLink(params: {
    series: string;
    id: number;
    download: number;
    cmd?: string;
  }): Promise<any>;
  getVodLinkByCmd(cmd: string, series?: number): Promise<any>;

  getSeriesGroups(): Promise<Data<Genre[]>>;
  getSeries(params: MoviesApiParams): Promise<Data<Programs<Video>>>;
  getSeriesLink(params: {
    series: string;
    id: number;
    download: number;
    cmd?: string;
  }): Promise<any>;
}
