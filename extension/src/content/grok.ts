import { grokAdapter } from "./adapters/grok";
import { installContentRelay } from "./relay";

export const PLATFORM = grokAdapter.platform;
installContentRelay(grokAdapter);
