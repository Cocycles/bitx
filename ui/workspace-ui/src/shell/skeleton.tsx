// Loading placeholders shaped like what replaces them: built from the real layout's classes, so nothing jumps when
// the data lands. Widths vary per row (fixed, not random: a re-render doesn't reshuffle them).
const W = [72, 54, 86, 61, 78, 47, 69, 83];

const Bar = ({ w, h = 12, r }: { w: number | string; h?: number; r?: number }) => (
  <span className="sk" style={{ width: typeof w === 'number' ? `${w}px` : w, height: h, borderRadius: r }} />
);

/// a unit's History: day groups of timeline rows, versions as cards and snaps as plain rows
export function HistorySkeleton() {
  const days = [
    [true, false, false, true],
    [false, true, false],
  ];
  return (
    <div className="page history" aria-busy="true" aria-label="Loading history">
      <div className="toolbar">
        <Bar w={190} h={30} r={8} />
        <Bar w={220} h={30} r={8} />
      </div>
      {days.map((rows, d) => (
        <section key={d} className="hday">
          <div className="hday-title"><Bar w={96} h={10} /></div>
          <div className="hlist">
            {rows.map((tag, i) => (
              <div key={i} className={`hentry ${tag ? 'is-tag' : 'is-snap'}`}>
                <span className="hnode sk-node" />
                <div className="hmain">
                  <div className="hrow">
                    <Bar w={tag ? 58 : 52} h={tag ? 20 : 13} r={6} />
                    <Bar w={`${W[(d * 4 + i) % W.length]}%`} h={13} />
                  </div>
                  {tag && <div className="hbody"><Bar w="64%" h={11} /></div>}
                  <div className="hmeta">
                    <Bar w={16} h={16} r={8} />
                    <Bar w={110} h={10} />
                  </div>
                </div>
              </div>
            ))}
          </div>
        </section>
      ))}
    </div>
  );
}

/// a unit page before its details arrive: header (avatar, scope, name, chips) and tab bar, then a body block
export function UnitSkeleton() {
  return (
    <div className="unit" aria-busy="true" aria-label="Loading unit">
      <header className="unit-head2">
        <div className="unit-title">
          <span className="tile lg sk" />
          <div className="unit-name sk-stack">
            <Bar w={170} h={11} />
            <Bar w={230} h={24} r={6} />
          </div>
          <div className="chips">
            {[56, 64, 82, 96].map((w) => <Bar key={w} w={w} h={22} r={7} />)}
          </div>
        </div>
        <nav className="tabs">
          {[92, 84, 62, 70, 120, 80].map((w, i) => (
            <span key={i} className="tab"><Bar w={w} h={14} /></span>
          ))}
        </nav>
      </header>
      <div className="tab-body">
        <div className="page"><ListSkeleton bare /></div>
      </div>
    </div>
  );
}

/// a list of rows (API exports, changed files, sidebar units…): an icon and a line of varying length
export function ListSkeleton({ rows = 8, bare }: { rows?: number; bare?: boolean }) {
  const list = (
    <div className="sk-list" aria-busy="true" aria-label="Loading">
      {Array.from({ length: rows }, (_, i) => (
        <div key={i} className="sk-row">
          <Bar w={18} h={18} r={5} />
          <Bar w={`${W[i % W.length]}%`} h={13} />
        </div>
      ))}
    </div>
  );
  return bare ? list : <div className="page">{list}</div>;
}

/// the Units page's card grid
export function CardsSkeleton({ cards = 8 }: { cards?: number }) {
  return (
    <div className="sk-cards" aria-busy="true" aria-label="Loading units">
      {Array.from({ length: cards }, (_, i) => (
        <div key={i} className="sk-card">
          <div className="sk sk-card-preview" />
          <div className="sk-row">
            <Bar w={22} h={22} r={6} />
            <Bar w={`${W[i % W.length]}%`} h={13} />
          </div>
          <Bar w="40%" h={10} />
        </div>
      ))}
    </div>
  );
}
