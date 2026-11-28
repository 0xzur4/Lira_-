export type TimezoneRegion =
  | "Asia"
  | "Europe"
  | "America"
  | "Australia"
  | "Pacific"
  | "Africa"
  | "UTC";

export interface TimezonePreset {
  id: string;
  badge: string;
  label: string;
  utcOffset: string;
  region: TimezoneRegion;
  tz: string;
}

export interface TimezoneOption {
  tz: string;
  region: TimezoneRegion;
  cityLabel: string;
  searchText: string;
}

export const TIMEZONE_REGIONS: TimezoneRegion[] = [
  "Asia",
  "Europe",
  "America",
  "Australia",
  "Pacific",
  "Africa",
  "UTC",
];

export const INDONESIA_TIMEZONE_PRESETS: TimezonePreset[] = [
  {
    id: "wib",
    badge: "WIB",
    label: "WIB · Asia/Jakarta (UTC+7)",
    utcOffset: "UTC+7",
    region: "Asia",
    tz: "Asia/Jakarta",
  },
  {
    id: "wita",
    badge: "WITA",
    label: "WITA · Asia/Makassar (UTC+8)",
    utcOffset: "UTC+8",
    region: "Asia",
    tz: "Asia/Makassar",
  },
  {
    id: "wit",
    badge: "WIT",
    label: "WIT · Asia/Jayapura (UTC+9)",
    utcOffset: "UTC+9",
    region: "Asia",
    tz: "Asia/Jayapura",
  },
];

const CURATED_ZONES_BY_REGION: Record<TimezoneRegion, string[]> = {
  Asia: [
    "Asia/Jakarta",
    "Asia/Pontianak",
    "Asia/Makassar",
    "Asia/Jayapura",
    "Asia/Singapore",
    "Asia/Kuala_Lumpur",
    "Asia/Bangkok",
    "Asia/Ho_Chi_Minh",
    "Asia/Manila",
    "Asia/Brunei",
    "Asia/Dili",
    "Asia/Tokyo",
    "Asia/Seoul",
    "Asia/Taipei",
    "Asia/Hong_Kong",
    "Asia/Shanghai",
    "Asia/Kolkata",
    "Asia/Dhaka",
    "Asia/Karachi",
    "Asia/Kathmandu",
    "Asia/Colombo",
    "Asia/Dubai",
    "Asia/Riyadh",
    "Asia/Qatar",
    "Asia/Tehran",
    "Asia/Jerusalem",
    "Asia/Almaty",
    "Asia/Tashkent",
  ],
  Europe: [
    "Europe/London",
    "Europe/Dublin",
    "Europe/Lisbon",
    "Europe/Paris",
    "Europe/Berlin",
    "Europe/Amsterdam",
    "Europe/Brussels",
    "Europe/Zurich",
    "Europe/Vienna",
    "Europe/Madrid",
    "Europe/Rome",
    "Europe/Prague",
    "Europe/Warsaw",
    "Europe/Stockholm",
    "Europe/Oslo",
    "Europe/Copenhagen",
    "Europe/Helsinki",
    "Europe/Athens",
    "Europe/Bucharest",
    "Europe/Kyiv",
    "Europe/Istanbul",
    "Europe/Moscow",
  ],
  America: [
    "America/New_York",
    "America/Toronto",
    "America/Chicago",
    "America/Mexico_City",
    "America/Denver",
    "America/Phoenix",
    "America/Los_Angeles",
    "America/Vancouver",
    "America/Anchorage",
    "America/Bogota",
    "America/Lima",
    "America/Santiago",
    "America/Sao_Paulo",
    "America/Argentina/Buenos_Aires",
    "America/Caracas",
    "America/Halifax",
    "America/St_Johns",
  ],
  Australia: [
    "Australia/Perth",
    "Australia/Darwin",
    "Australia/Adelaide",
    "Australia/Brisbane",
    "Australia/Sydney",
    "Australia/Melbourne",
    "Australia/Hobart",
  ],
  Pacific: [
    "Pacific/Auckland",
    "Pacific/Fiji",
    "Pacific/Port_Moresby",
    "Pacific/Guam",
    "Pacific/Honolulu",
    "Pacific/Tahiti",
    "Pacific/Apia",
    "Pacific/Noumea",
  ],
  Africa: [
    "Africa/Cairo",
    "Africa/Johannesburg",
    "Africa/Lagos",
    "Africa/Nairobi",
    "Africa/Casablanca",
    "Africa/Algiers",
    "Africa/Tunis",
    "Africa/Accra",
    "Africa/Addis_Ababa",
    "Africa/Dar_es_Salaam",
  ],
  UTC: [
    "UTC",
    "Etc/UTC",
    "Etc/GMT",
    "Etc/GMT-7",
    "Etc/GMT-8",
    "Etc/GMT-9",
    "Etc/GMT+5",
    "Etc/GMT+8",
  ],
};

function toCityLabel(tz: string): string {
  if (tz === "UTC") return "UTC (Coordinated Universal Time)";
  const parts = tz.split("/");
  if (parts.length <= 1) return tz;
  return parts
    .slice(1)
    .join(" / ")
    .replace(/_/g, " ");
}

export function extractRegionFromTz(tz: string): TimezoneRegion {
  if (tz === "UTC" || tz.startsWith("Etc/")) return "UTC";
  const prefix = tz.split("/")[0];
  if ((TIMEZONE_REGIONS as string[]).includes(prefix)) {
    return prefix as TimezoneRegion;
  }
  return "Asia";
}

function buildTimezoneCatalog(): TimezoneOption[] {
  const seen = new Set<string>();
  const all: TimezoneOption[] = [];

  const pushZone = (region: TimezoneRegion, tz: string) => {
    if (seen.has(tz)) return;
    seen.add(tz);
    const cityLabel = toCityLabel(tz);
    all.push({
      tz,
      region,
      cityLabel,
      searchText: `${tz} ${cityLabel} ${region}`.toLowerCase(),
    });
  };

  for (const region of TIMEZONE_REGIONS) {
    for (const tz of CURATED_ZONES_BY_REGION[region]) {
      pushZone(region, tz);
    }
  }

  // Enrich with full browser/WebView IANA database when available
  try {
    const intlWithValues = Intl as unknown as {
      supportedValuesOf?: (key: string) => string[];
    };
    if (typeof intlWithValues.supportedValuesOf === "function") {
      for (const tz of intlWithValues.supportedValuesOf("timeZone")) {
        const prefix = tz.split("/")[0];
        if (tz === "UTC" || tz.startsWith("Etc/")) {
          pushZone("UTC", tz);
        } else if ((TIMEZONE_REGIONS as string[]).includes(prefix)) {
          pushZone(prefix as TimezoneRegion, tz);
        }
      }
    }
  } catch {
    // Curated list already covers all regions cleanly
  }

  return all;
}

export const ALL_TIMEZONE_OPTIONS: TimezoneOption[] = buildTimezoneCatalog();

export function getZonesForRegion(region: TimezoneRegion): TimezoneOption[] {
  return ALL_TIMEZONE_OPTIONS.filter((z) => z.region === region);
}

export interface FormattedZoneClock {
  time: string;
  date: string;
  offsetLabel: string;
}

export function formatClockForTimezone(
  date: Date,
  tz: string,
): FormattedZoneClock {
  try {
    const time = new Intl.DateTimeFormat("id-ID", {
      timeZone: tz,
      hour: "2-digit",
      minute: "2-digit",
      second: "2-digit",
      hour12: false,
    }).format(date);

    const dateLabel = new Intl.DateTimeFormat("id-ID", {
      timeZone: tz,
      weekday: "long",
      day: "numeric",
      month: "long",
      year: "numeric",
    }).format(date);

    const tzParts = new Intl.DateTimeFormat("en-US", {
      timeZone: tz,
      timeZoneName: "shortOffset",
    }).formatToParts(date);
    const offsetRaw =
      tzParts.find((p) => p.type === "timeZoneName")?.value ?? "UTC";
    const offsetLabel = offsetRaw.replace(/^GMT/, "UTC");

    return { time, date: dateLabel, offsetLabel };
  } catch {
    return {
      time: date.toISOString().slice(11, 19),
      date: date.toISOString().slice(0, 10),
      offsetLabel: "UTC",
    };
  }
}
