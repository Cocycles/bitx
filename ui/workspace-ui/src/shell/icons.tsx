// Inline icons (stroke, 24 grid): no icon font or package.
import type { SVGProps } from 'react';

const make = (d: string | string[]) =>
  function Icon(props: SVGProps<SVGSVGElement> & { size?: number }) {
    const { size = 16, ...rest } = props;
    return (
      <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth={1.8} strokeLinecap="round" strokeLinejoin="round" {...rest}>
        {(Array.isArray(d) ? d : [d]).map((p, i) => <path key={i} d={p} />)}
      </svg>
    );
  };

export const SearchIcon = make(['M11 19a8 8 0 1 0 0-16 8 8 0 0 0 0 16z', 'm21 21-4.3-4.3']);
export const BoxIcon = make(['M21 8 12 3 3 8v8l9 5 9-5V8z', 'm3 8 9 5 9-5', 'M12 13v8']);
export const HomeIcon = make(['M3 10.5 12 3l9 7.5V20a1 1 0 0 1-1 1h-5v-6H9v6H4a1 1 0 0 1-1-1z']);
export const CodeIcon = make(['m16 18 6-6-6-6', 'm8 6-6 6 6 6']);
export const EyeIcon = make(['M2 12s3.6-7 10-7 10 7 10 7-3.6 7-10 7S2 12 2 12z', 'M12 15a3 3 0 1 0 0-6 3 3 0 0 0 0 6z']);
export const GridIcon = make(['M3 3h7v7H3z', 'M14 3h7v7h-7z', 'M14 14h7v7h-7z', 'M3 14h7v7H3z']);
export const FlowIcon = make(['M6 3v12', 'M18 9a3 3 0 1 0 0-6 3 3 0 0 0 0 6z', 'M6 21a3 3 0 1 0 0-6 3 3 0 0 0 0 6z', 'M18 9a9 9 0 0 1-9 9']);
export const ClockIcon = make(['M12 21a9 9 0 1 0 0-18 9 9 0 0 0 0 18z', 'M12 7v5l3 2']);
export const ExternalIcon = make(['M15 3h6v6', 'M10 14 21 3', 'M18 13v6a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h6']);
export const CopyIcon = make(['M20 9h-9a2 2 0 0 0-2 2v9a2 2 0 0 0 2 2h9a2 2 0 0 0 2-2v-9a2 2 0 0 0-2-2z', 'M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1']);
export const CheckIcon = make('M20 6 9 17l-5-5');
export const ChevronIcon = make('m9 18 6-6-6-6');
export const LaneIcon = make(['M6 3v18', 'M18 3v6', 'M18 9a6 6 0 0 1-6 6H6']);
export const FileIcon = make(['M14 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8z', 'M14 2v6h6']);
export const MonitorIcon = make(['M3 4h18v12H3z', 'M8 20h8', 'M12 16v4']);
export const TabletIcon = make(['M6 2h12a2 2 0 0 1 2 2v16a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2z', 'M11 18h2']);
export const PhoneIcon = make(['M8 2h8a2 2 0 0 1 2 2v16a2 2 0 0 1-2 2H8a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2z', 'M11 18h2']);
/** review: a shield with a check - verified, safe to ship (not radiating lines, which read as a loading spinner) */
export const ReviewIcon = make(['M12 3l7 3v5.5c0 4.3-2.9 7.9-7 9.5-4.1-1.6-7-5.2-7-9.5V6z', 'M9 12l2.2 2.2L15.5 10']);
export const RefreshIcon = make(['M20 11a8 8 0 1 0-2.3 5.7', 'M20 4v7h-7']);
export const LayersIcon = make(['M12 3l9 5-9 5-9-5z', 'M3 13l9 5 9-5']);
export const GraphIcon = make(['M6 6m-2 0a2 2 0 1 0 4 0a2 2 0 1 0-4 0', 'M18 8m-2 0a2 2 0 1 0 4 0a2 2 0 1 0-4 0', 'M9 18m-2 0a2 2 0 1 0 4 0a2 2 0 1 0-4 0', 'M8 6.5l8 1.2', 'M7 8l1.5 8', 'M16.5 9.5l-6 7']);
export const DocIcon = make(['M6 3h8l4 4v14H6z', 'M14 3v4h4', 'M9 12h6', 'M9 16h6']);
export const SidebarIcon = make(['M4 4h16v16H4z', 'M9 4v16']);
export const ChevronRightIcon = make('M9 6l6 6-6 6');
export const SunIcon = make(['M12 12m-4 0a4 4 0 1 0 8 0a4 4 0 1 0-8 0', 'M12 2v2', 'M12 20v2', 'M4.9 4.9l1.4 1.4', 'M17.7 17.7l1.4 1.4', 'M2 12h2', 'M20 12h2', 'M4.9 19.1l1.4-1.4', 'M17.7 6.3l1.4-1.4']);
export const MoonIcon = make('M20 14.5A8 8 0 0 1 9.5 4a8 8 0 1 0 10.5 10.5z');
export const ExpandIcon = make(['M7 9l5-5 5 5', 'M7 15l5 5 5-5']);
export const CollapseIcon = make(['M7 4l5 5 5-5', 'M7 20l5-5 5 5']);
