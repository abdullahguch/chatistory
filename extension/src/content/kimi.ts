import { kimiAdapter } from "./adapters/kimi";
import { installContentRelay } from "./relay";

export const PLATFORM = kimiAdapter.platform;
installContentRelay(kimiAdapter);
