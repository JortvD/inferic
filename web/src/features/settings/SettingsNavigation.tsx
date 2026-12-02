import { Select } from "@/components/Select";
import { navigate } from "@/lib/navigation";

import { settingsGroups, type SettingsSectionId } from "./sections";

export function SettingsNavigation({ active }: { active: SettingsSectionId }) {
  return (
    <>
      <label className="grid gap-1.5 text-sm font-medium text-slate-800 md:hidden">
        Settings section
        <Select value={active} onChange={(event) => navigate(`/settings?tab=${event.currentTarget.value}`)}>
          {settingsGroups.map((group) => (
            <optgroup key={group.title} label={group.title}>
              {group.entries.map((entry) => (
                <option key={entry.id} value={entry.id}>
                  {entry.label}
                </option>
              ))}
            </optgroup>
          ))}
        </Select>
      </label>
      <nav
        aria-label="Settings"
        className="hidden space-y-4 rounded-xl border border-slate-200 bg-white p-3 shadow-xs md:block"
      >
        {settingsGroups.map((group) => (
          <div key={group.title}>
            <div className="px-2.5 pb-1 text-xs font-semibold text-slate-500">{group.title}</div>
            <ul className="space-y-0.5">
              {group.entries.map((entry) => (
                <li key={entry.id}>
                  <a
                    href={`/settings?tab=${entry.id}`}
                    aria-current={active === entry.id ? "page" : undefined}
                    className="block rounded-lg px-2.5 py-2 text-sm font-medium text-slate-700 hover:bg-slate-100 aria-[current=page]:bg-blue-50 aria-[current=page]:font-semibold aria-[current=page]:text-accent"
                  >
                    {entry.label}
                  </a>
                </li>
              ))}
            </ul>
          </div>
        ))}
      </nav>
    </>
  );
}
