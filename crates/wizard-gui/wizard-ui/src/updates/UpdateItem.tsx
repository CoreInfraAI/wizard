import { ErrorText } from "../components/ErrorText";
import { AppLogo } from "../components/AppLogo";
import { TransferCard } from "../components/ui/TransferCard";
import { useSidebarAction } from "../components/catalyst/sidebar-layout";
import { megabytes } from "../agents/desktop_install_state";
import { type UpdateObservation, updateProgress } from "./update";

// Show progress and updates that need the user's attention.
export function UpdateItem({ state, onOpen }: {
  state: UpdateObservation;
  onOpen: () => void;
}) {
  const sidebarAction = useSidebarAction();
  const current = state.state;
  if (current && (current.status === "downloading" || current.status === "installing" || current.status === "failed" || current.status === "deferred")) {
    return <TransferCard variant="compact" brand="wizard" name="Wizard" icon={<AppLogo markOnly />}
      status={current.status === "downloading"
        ? `${megabytes(current.received)} / ${current.total ? megabytes(current.total) : "…"} МБ`
        : current.status === "installing" ? "Устанавливается…"
        : current.status === "deferred" ? "Обновление отложено" : "Не удалось обновить"}
      downloading={current.status === "downloading"} progress={updateProgress(current)}
      filled={current.status === "installing"}
      tone={current.status === "failed" ? "error" : "default"}
      onOpen={() => sidebarAction(onOpen)} />;
  }
  return state.error ? <div className="px-2"><ErrorText>{state.error}</ErrorText></div> : null;
}
