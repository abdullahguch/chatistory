import { qwenAdapter } from "./adapters/qwen";
import { installContentRelay } from "./relay";

export const PLATFORM = qwenAdapter.platform;
installContentRelay(qwenAdapter);
