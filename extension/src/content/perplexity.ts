import { perplexityAdapter } from "./adapters/perplexity";
import { installContentRelay } from "./relay";

export const PLATFORM = perplexityAdapter.platform;
installContentRelay(perplexityAdapter);
