import { metaAiAdapter } from "./adapters/meta_ai";
import { installContentRelay } from "./relay";

export const PLATFORM = metaAiAdapter.platform;
installContentRelay(metaAiAdapter);
