import { zaiAdapter } from "./adapters/zai";
import { installContentRelay } from "./relay";

export const PLATFORM = zaiAdapter.platform;
installContentRelay(zaiAdapter);
