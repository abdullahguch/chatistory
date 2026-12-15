import { poeAdapter } from "./adapters/poe";
import { installContentRelay } from "./relay";

export const PLATFORM = poeAdapter.platform;
installContentRelay(poeAdapter);
