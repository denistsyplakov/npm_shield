import { type SubmitEvent, useEffect, useId, useState } from "react";

import { errorMessage, getSettings, saveSettings, type Settings } from "../api";
import { DAYS, formatNumber, type NounForms, plural } from "../format";

const DOWNLOADS: NounForms = ["скачивание", "скачивания", "скачиваний"];

type NumberName = "minAgeDays" | "cacheLimitGb" | "minDownloads";

/** The allowed range of each number, ends included. */
const RANGES: Record<NumberName, readonly [min: number, max: number]> = {
  minAgeDays: [0, 3650],
  cacheLimitGb: [1, 100_000],
  minDownloads: [1, 1_000_000_000],
};

export function SettingsPage() {
  const [settings, setSettings] = useState<Settings>();
  const [error, setError] = useState<string>();

  useEffect(() => {
    const controller = new AbortController();
    getSettings(controller.signal).then(setSettings, (error: unknown) => {
      if (!controller.signal.aborted) {
        setError(errorMessage(error));
      }
    });
    return () => controller.abort();
  }, []);

  return (
    <>
      <h1>Настройки</h1>
      {error && (
        <p className="message message-error" role="alert">
          Не удалось загрузить настройки: {error}
        </p>
      )}
      {settings && <SettingsForm initial={settings} />}
    </>
  );
}

/** What the user typed; numbers may be invalid. */
type Values = Record<NumberName, string> & { downloadsFilterEnabled: boolean };

type Status = { kind: "editing" | "saving" | "saved" } | { kind: "failed"; error: string };

function SettingsForm({ initial }: { initial: Settings }) {
  const [saved, setSaved] = useState(initial);
  const [values, setValues] = useState(() => toValues(initial));
  const [status, setStatus] = useState<Status>({ kind: "editing" });

  const minAgeDays = parse("minAgeDays", values.minAgeDays);
  const cacheLimitGb = parse("cacheLimitGb", values.cacheLimitGb);
  // An invalid value in the disabled field must not prevent saving: the user cannot correct it.
  const minDownloads =
    parse("minDownloads", values.minDownloads) ??
    (values.downloadsFilterEnabled ? undefined : saved.minDownloads);

  function change(changes: Partial<Values>) {
    setValues({ ...values, ...changes });
    setStatus({ kind: "editing" });
  }

  async function handleSubmit(event: SubmitEvent) {
    event.preventDefault();
    if (minAgeDays === undefined || cacheLimitGb === undefined || minDownloads === undefined) {
      return;
    }
    setStatus({ kind: "saving" });
    try {
      const { downloadsFilterEnabled } = values;
      const result = await saveSettings({
        minAgeDays,
        cacheLimitGb,
        downloadsFilterEnabled,
        minDownloads,
      });
      setSaved(result);
      setValues(toValues(result));
      setStatus({ kind: "saved" });
    } catch (error) {
      setStatus({ kind: "failed", error: errorMessage(error) });
    }
  }

  const isValid =
    minAgeDays !== undefined && cacheLimitGb !== undefined && minDownloads !== undefined;
  return (
    <form onSubmit={(event) => void handleSubmit(event)}>
      <fieldset className="panel settings" disabled={status.kind === "saving"}>
        <section>
          <NumberField
            name="minAgeDays"
            label="Минимальный возраст версии (N)"
            unit={plural(minAgeDays ?? 0, DAYS)}
            hint="Более новые версии скрыты от npm."
            value={values.minAgeDays}
            isValid={minAgeDays !== undefined}
            onChange={(minAgeDays) => change({ minAgeDays })}
          />
        </section>
        <section>
          <NumberField
            name="cacheLimitGb"
            label="Лимит размера кэша"
            unit="ГБ"
            hint="При превышении удаляются записи, которые дольше всего не запрашивались."
            value={values.cacheLimitGb}
            isValid={cacheLimitGb !== undefined}
            onChange={(cacheLimitGb) => change({ cacheLimitGb })}
          />
        </section>
        <section>
          <label className="checkbox">
            <input
              type="checkbox"
              checked={values.downloadsFilterEnabled}
              onChange={(event) => change({ downloadsFilterEnabled: event.target.checked })}
            />
            Скрывать пакеты с малым числом скачиваний
          </label>
          <NumberField
            name="minDownloads"
            label="Минимум скачиваний за последнюю неделю (M)"
            unit={plural(minDownloads ?? 0, DOWNLOADS)}
            value={values.minDownloads}
            isValid={minDownloads !== undefined}
            disabled={!values.downloadsFilterEnabled}
            onChange={(minDownloads) => change({ minDownloads })}
          />
        </section>
      </fieldset>
      <div className="form-actions">
        <button
          type="submit"
          className="button button-primary"
          disabled={!isValid || status.kind === "saving"}
        >
          Сохранить
        </button>
        {status.kind === "saved" && (
          <p className="message message-success" role="status">
            Настройки сохранены
          </p>
        )}
        {status.kind === "failed" && (
          <p className="message message-error" role="alert">
            Не удалось сохранить: {status.error}
          </p>
        )}
      </div>
    </form>
  );
}

interface NumberFieldProps {
  name: NumberName;
  label: string;
  unit: string;
  hint?: string;
  value: string;
  isValid: boolean;
  disabled?: boolean;
  onChange: (value: string) => void;
}

function NumberField(props: NumberFieldProps) {
  const { name, label, unit, hint, value, isValid, disabled = false, onChange } = props;
  const id = useId();
  const [min, max] = RANGES[name];
  return (
    <div className="field">
      <label htmlFor={id}>{label}</label>
      <div className="number">
        <input
          id={id}
          className="input"
          inputMode="numeric"
          autoComplete="off"
          value={value}
          disabled={disabled}
          aria-invalid={!isValid}
          aria-describedby={isValid ? undefined : `${id}-error`}
          onChange={(event) => onChange(event.target.value)}
        />
        <span className={disabled ? "muted" : undefined}>{unit}</span>
      </div>
      {!isValid && (
        <span id={`${id}-error`} className="field-error">
          Введите целое число от {formatNumber(min)} до {formatNumber(max)}
        </span>
      )}
      {hint && <span>{hint}</span>}
    </div>
  );
}

function toValues(settings: Settings): Values {
  return {
    minAgeDays: String(settings.minAgeDays),
    cacheLimitGb: String(settings.cacheLimitGb),
    downloadsFilterEnabled: settings.downloadsFilterEnabled,
    minDownloads: String(settings.minDownloads),
  };
}

/** `undefined` if the text is not a whole number in the allowed range. */
function parse(name: NumberName, text: string): number | undefined {
  const [min, max] = RANGES[name];
  const value = Number(text);
  return /^\d+$/.test(text.trim()) && value >= min && value <= max ? value : undefined;
}
