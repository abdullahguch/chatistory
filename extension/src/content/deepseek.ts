import { deepseekAdapter } from "./adapters/deepseek";
import { installContentRelay } from "./relay";

export const PLATFORM = deepseekAdapter.platform;
installContentRelay(deepseekAdapter);
