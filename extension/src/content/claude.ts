import { claudeAdapter } from "./adapters/claude";
import { installContentRelay } from "./relay";

export const PLATFORM = claudeAdapter.platform;
installContentRelay(claudeAdapter);
