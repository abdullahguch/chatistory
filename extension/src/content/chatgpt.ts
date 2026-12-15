import { chatgptAdapter } from "./adapters/chatgpt";
import { installContentRelay } from "./relay";

export const PLATFORM = chatgptAdapter.platform;
installContentRelay(chatgptAdapter);
