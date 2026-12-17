import { invoke } from "@tauri-apps/api/core";
import { useEffect, useRef, useState } from "react";
import { AppLogo } from "../components/AppLogo";
import { Button } from "../components/catalyst/button";
import { Dialog } from "../components/catalyst/dialog";
import { Text } from "../components/catalyst/text";
import { DialogHeader } from "../components/ui/DialogHeader";
import { ActionBar } from "../components/ui/Layout";
import { TransferCard } from "../components/ui/TransferCard";
import { ErrorText } from "../components/ErrorText";
import { megabytes } from "../agents/desktop_install_state";
import { type UpdateObservation, updateProgress, useApplicationVersion } from "./update";

export function UpdateDialog({ observation, onClose }: { observation: UpdateObservation; onClose: () => void }) {
  const currentVersion = useApplicationVersion();
  const state = observation.state;
  const [pending, setPending] = useState(false);
  const [error, setError] = useState<string>();
  const inFlight = useRef(false);
  const title = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (document.activeElement === document.body) title.current?.querySelector<HTMLElement>("h2")?.focus();
  }, [state?.status]);
  const downloading = state?.status === "downloading";
  const installing = state?.status === "installing";
  const complete = state?.status === "up_to_date";
  const deferred = state?.status === "deferred";
  const progress = updateProgress(state);
  async function retry() {
    if (inFlight.current) return;
    inFlight.current = true;
    setPending(true);
    setError(undefined);
    try { await invoke("retry_update_check"); }
    catch (cause) { setError(typeof cause === "string" ? cause : "Не удалось выполнить действие. Попробуйте ещё раз."); }
    finally { inFlight.current = false; setPending(false); }
  }
  return <Dialog open size="md" onClose={onClose} className="setup-dialog setup-dialog-compact">
    <div ref={title}><DialogHeader title="Обновление Wizard" closeLabel="Свернуть обновление" onClose={onClose} /></div>
    <div className="onboarding-install-grid" data-focused="true">
      <TransferCard name="Wizard" brand="wizard" icon={<AppLogo markOnly />}
        version={!downloading && !installing && currentVersion ? `Версия ${currentVersion}` : undefined}
        status={downloading ? `Скачивается${progress === undefined ? "…" : ` · ${progress}%`}`
          : installing ? "Устанавливается…"
          : complete ? ""
          : deferred ? "Обновление отложено"
          : state?.status === "failed" ? "Не удалось обновить Wizard"
          : "Проверяем версию…"}
        detail={downloading ? `${megabytes(state.received)} / ${state.total ? megabytes(state.total) : "…"} МБ` : undefined}
        downloading={downloading} progress={progress} filled={installing || complete}
        tone={complete ? "success" : state?.status === "failed" ? "error" : "default"} />
    </div>
    {(downloading || installing) && <Text className="mt-4">Wizard установит обновление и перезапустится автоматически.</Text>}
    {(error || observation.error || state?.status === "failed") && <div className="mt-4" role="alert"><ErrorText>{error ?? observation.error ?? (state?.status === "failed" ? state.message : undefined)}</ErrorText></div>}
    {state?.status === "failed" && <Text className="mt-4">Wizard повторит попытку автоматически. Можно повторить сейчас.</Text>}
    {deferred && <Text className="mt-4">Для установки версии {state.version} нужно подтверждение администратора. Если запрос не появился, запустите Wizard из меню приложений.</Text>}
    <ActionBar className="mt-6">
      {complete ? <Button onClick={onClose}>Готово</Button>
        : state?.status === "failed" || deferred ? <Button disabled={pending || !!observation.error} onClick={() => void retry()}>{deferred ? "Установить" : "Повторить"}</Button>
        : <Button outline onClick={onClose}>Свернуть</Button>}
    </ActionBar>
  </Dialog>;
}
