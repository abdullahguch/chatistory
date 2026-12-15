import { piAdapter } from "./adapters/pi";
import { installContentRelay } from "./relay";

export const PLATFORM = piAdapter.platform;
installContentRelay(piAdapter);
