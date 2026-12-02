import { Badge } from "@/components/Badge";
import { Button } from "@/components/Button";
import { Card } from "@/components/Card";
import { DataTable } from "@/components/DataTable";
import { muted } from "@/components/styles";
import type { GatewayStatus, OfferExclusion } from "@/features/gateway/types";
import { formatPrice } from "@/lib/format";

import { OfferNote } from "./OfferNote";

const exclusionLabels = {
  unsupported_platform: ["Unsupported", "Unsupported GPU platform"],
  region_excluded: ["Region blocked", "Region outside the allowlist"],
  above_hourly_cap: ["Over cap", "Spot price is above the hourly cap"],
  no_project: ["No project", "No enabled project in this region"],
  no_eligible_placement: ["No placement", "No eligible single-GPU preset or usable subnet"],
  no_compatible_image: ["No image", "No compatible AMD64 CUDA 13 image found"],
  image_check_unavailable: ["Image check failed", "Nebius could not confirm a compatible image"],
} satisfies Record<OfferExclusion, readonly [string, string]>;

const offerNames: Record<string, string> = {
  "gpu-b200-sxm": "B200 NVLink",
  "gpu-b200-sxm-a": "B200 NVLink",
  "gpu-b300-sxm": "B300",
  "gpu-h100-sxm": "H100",
  "gpu-h200-sxm": "H200",
  "gpu-rtx6000": "RTX PRO 6000",
  "gpu-rtx6000-a": "RTX PRO 6000",
};

const scoreFormat = new Intl.NumberFormat(undefined, { maximumFractionDigits: 3 });

export interface OfferFilter {
  hideIneligible: boolean;
  setHideIneligible: (hidden: boolean) => void;
}

interface OffersTableProps extends OfferFilter {
  worker: GatewayStatus["worker"];
  scores: GatewayStatus["gpu_scores"];
}

export function OffersTable({ worker, scores, hideIneligible, setHideIneligible }: OffersTableProps) {
  const offers = worker.offers ?? [];
  const visibleOffers = hideIneligible ? offers.filter((offer) => !offer.exclusion) : offers;
  return (
    <Card
      title="Offers"
      titleId="offers-title"
      action={
        <div className="flex items-center gap-1 sm:gap-3">
          {worker.offers_updated_at && (
            <time
              className="whitespace-nowrap text-xs tabular-nums text-slate-600"
              dateTime={new Date(worker.offers_updated_at * 1000).toISOString()}
              title={new Date(worker.offers_updated_at * 1000).toLocaleString()}
            >
              Updated{" "}
              {new Date(worker.offers_updated_at * 1000).toLocaleTimeString(undefined, {
                hour: "2-digit",
                minute: "2-digit",
                hourCycle: "h23",
              })}
            </time>
          )}
          <Button compact aria-pressed={hideIneligible} onClick={() => setHideIneligible(!hideIneligible)}>
            {hideIneligible ? "Show ineligible" : "Hide ineligible"}
          </Button>
        </div>
      }
    >
      {visibleOffers.length === 0 ? (
        <p className={muted}>
          {offers.length
            ? "No eligible offers."
            : worker.offers_updated_at
              ? "No spot quotes available."
              : "Waiting for spot offers."}
        </p>
      ) : (
        <DataTable
          label="Spot offers"
          columns={[
            "Order",
            "Provider",
            "GPU",
            "Region",
            "Preset",
            "Penalty",
            "Score",
            "GPU / hour",
            "Score / $",
            "Eligibility",
          ]}
          compact
        >
          {visibleOffers.map((offer, index) => {
            const name =
              offerNames[offer.platform] ??
              (offer.gpu || offer.platform).replace(/^Preemptible\s+/i, "").replace(/^NVIDIA®?\s+/i, "");
            const eligibility = offer.exclusion ? exclusionLabels[offer.exclusion] : null;
            const score = ((scores[offer.platform] ?? 1) * (100 - offer.penalty_percent)) / 100;
            return (
              <tr
                key={[offer.provider, offer.region, offer.project, offer.platform, offer.preset].join("/")}
                className="whitespace-nowrap"
              >
                <td className="text-slate-600">{offer.exclusion ? "—" : index + 1}</td>
                <td>{offer.provider}</td>
                <td className="whitespace-nowrap">
                  <span className="font-medium" title={offer.gpu || offer.platform}>
                    {name}
                  </span>
                  {offer.vram_gb_per_gpu != null && (
                    <>
                      {" "}
                      <span className="text-xs text-slate-600">{offer.vram_gb_per_gpu} GB</span>
                    </>
                  )}
                </td>
                <td className="whitespace-nowrap">{offer.region}</td>
                <td>
                  {offer.preset ? (
                    <code
                      className="block max-w-36 truncate"
                      title={[offer.preset, offer.project].filter(Boolean).join(" · ")}
                    >
                      {offer.preset}
                    </code>
                  ) : (
                    "—"
                  )}
                </td>
                <td>{offer.exclusion ? "—" : `${offer.penalty_percent}%`}</td>
                <td>{offer.exclusion ? "—" : scoreFormat.format(score)}</td>
                <td className="font-medium">{formatPrice(offer.gpu_hour_microusd)}</td>
                <td>
                  {offer.exclusion ? "—" : scoreFormat.format((score * 1_000_000) / offer.gpu_hour_microusd)}
                </td>
                <td className="whitespace-nowrap">
                  {eligibility ? (
                    <OfferNote label={eligibility[1]}>
                      <Badge tone="neutral">{eligibility[0]}</Badge>
                    </OfferNote>
                  ) : (
                    <Badge tone="success">Eligible</Badge>
                  )}
                </td>
              </tr>
            );
          })}
        </DataTable>
      )}
    </Card>
  );
}
