import { copilotAdapter } from "./adapters/copilot";
import { installContentRelay } from "./relay";

export const PLATFORM = copilotAdapter.platform;
installContentRelay(copilotAdapter);
