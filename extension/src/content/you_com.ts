import { youComAdapter } from "./adapters/you_com";
import { installContentRelay } from "./relay";

export const PLATFORM = youComAdapter.platform;
installContentRelay(youComAdapter);
