import { setting } from "@/config/settings";
import axios, { AxiosInstance, AxiosError } from "axios";
import { isAddressRefused, relayAgents } from "@/infra/upstreamGuard";
import { onSettingChange } from "@/config/settings";
import { logger } from "@/infra/logger";

const httpClient: AxiosInstance = axios.create({
  ...relayAgents,
  timeout: setting<number>("apiTimeoutMs"),

  validateStatus: (status) => status !== 429,
});

const MAX_RETRIES = () => setting<number>("apiRetries");
onSettingChange((key) => {
  if (key === "apiTimeoutMs") httpClient.defaults.timeout = setting<number>("apiTimeoutMs");
});
const RETRY_DELAY = 1000;

httpClient.interceptors.response.use(
  (response) => {
    return response;
  },
  async (error: AxiosError) => {
    const config = error.config as any;

    const isAborted = error.message?.toLowerCase().includes("aborted") || 
                      error.code === "ERR_CANCELED";
    const isTimeout = error.code === "ECONNABORTED" || error.code === "ETIMEDOUT" || error.message?.toLowerCase().includes("timeout");

    if (!config || config.responseType === "stream" || config.skipRetry || isAddressRefused(error) || isAborted || isTimeout || config.__retryCount >= MAX_RETRIES()) {
      return Promise.reject(error);
    }

    // `retry429: false`: who asked waits out a 429 itself (services/portalPace.ts).
    const shouldRetry = (error.response?.status === 429 && config.retry429 !== false) || !error.response;

    if (shouldRetry) {
      config.__retryCount = (config.__retryCount || 0) + 1;

      let delay = RETRY_DELAY * Math.pow(2, config.__retryCount - 1);

      if (error.response?.status === 429) {
        delay = Math.floor(Math.random() * (30000 - 10000 + 1) + 10000);
      }

      const errorMessage = error.response
        ? `Status ${error.response.status}`
        : error.message;

      logger.warn(
        `[HttpClient] Request failed: ${errorMessage}. Retrying (${config.__retryCount}/${MAX_RETRIES()}) in ${delay}ms...`,
      );

      await new Promise((resolve) => setTimeout(resolve, delay));

      return httpClient(config);
    }

    return Promise.reject(error);
  },
);

export { httpClient };
