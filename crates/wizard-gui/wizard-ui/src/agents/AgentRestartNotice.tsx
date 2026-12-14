import { StateNotice } from "../components/ui/StateNotice";

export const configurationUpdatedNotice = "Обновлена конфигурация. Требуется перезапуск агента.";
export const restartRequiredLabel = "Требуется перезапуск";

export function AgentRestartNotice() {
  return <StateNotice tone="warning">{configurationUpdatedNotice}</StateNotice>;
}
