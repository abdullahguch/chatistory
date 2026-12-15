import { mistralAdapter } from "./adapters/mistral";
import { installContentRelay } from "./relay";

export const PLATFORM = mistralAdapter.platform;
installContentRelay(mistralAdapter);
