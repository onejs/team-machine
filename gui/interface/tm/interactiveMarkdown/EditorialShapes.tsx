import { useEffect } from 'react'
import { useValue, Values, type MotionStyle, type Value } from 'one/values'

const PERIOD_MS = 12_000
const SAMPLES = Array.from({ length: 81 }, (_, i) => i / 80)
const TAU = 2 * Math.PI

const COLUMNS = [
  {
    kicker: '01 · CURVED CONTOURS',
    title: 'Wrapping CoreText around live geometry',
    paragraphs: [
      'Every line of text in this workspace is measured and wrapped natively in C++ and rendered by CoreText with zero browser views. When a circular or polygonal exclusion moves across the column, each line recomputes its available span at display refresh rate.',
      'Margins stay crisp along every sphere and diamond. Hyphenation, ligatures, and optical kerning stay locked at 60 fps while the layout engine streams new tokens above and resizes synchronously with zero trailing lag.',
    ],
    shapes: [
      {
        side: 'left' as const,
        outside: 'circle(50%) border-box',
        paint: {
          borderRadius: '50%',
          background: 'radial-gradient(circle at 32% 28%, #ffd2a8 0%, #e87240 48%, #732316 100%)',
        },
        ratio: 1,
        baseSize: 66,
        phase: 0.0,
      },
      {
        side: 'right' as const,
        outside: 'polygon(50% 0, 100% 50%, 50% 100%, 0 50%) border-box',
        svg: 'diamond' as const,
        paint: {},
        ratio: 1,
        baseSize: 66,
        phase: 0.42,
      },
    ],
  },
  {
    kicker: '02 · ANGULAR GEOMETRY',
    title: 'Polygons, tables, diffs and charts in one pass',
    paragraphs: [
      'Diagonal edges from CSS polygon exclusions carve clean triangular slopes directly through flowing paragraphs. Rather than approximating rectangles, the C++ inline engine intersects every baseline against the exact polygon segments.',
      'The same layout pass handles syntax-highlighted code fences, borderless comparison tables, synchronous SVG sparklines, and multi-series area charts inside a single scrollable chat feed.',
    ],
    shapes: [
      {
        side: 'left' as const,
        outside: 'polygon(50% 0, 100% 100%, 0 100%) border-box',
        svg: 'triangle' as const,
        paint: {},
        ratio: 0.96,
        baseSize: 70,
        phase: 0.24,
      },
      {
        side: 'right' as const,
        outside: 'border-box',
        paint: {
          borderRadius: 18,
          background: 'linear-gradient(145deg, #98baff 0%, #446ee0 52%, #1d2f7a 100%)',
        },
        ratio: 0.78,
        baseSize: 62,
        phase: 0.68,
      },
    ],
  },
  {
    kicker: '03 · CONTINUOUS REFLOW',
    title: 'Native macOS speed from first bounce to fleet scale',
    paragraphs: [
      'Team Machine opens in under half a second with both your fleet sidebar and active conversation painted on frame one. Local SQLite sync hydrates instantly while live updates stream over your private Cloudflare relay.',
      'Liquid Glass toolbars, native menus, drag-and-drop attachments, and full CSS layout primitives live side by side across Mac, iPhone, Linux, and web in one unified native tree.',
    ],
    shapes: [
      {
        side: 'left' as const,
        outside: 'ellipse(50% 50%) border-box',
        paint: {
          borderRadius: '50%',
          background: 'radial-gradient(circle at 34% 28%, #e8b0ff 0%, #9b4dca 52%, #471c6b 100%)',
        },
        ratio: 0.68,
        baseSize: 70,
        phase: 0.52,
      },
      {
        side: 'right' as const,
        outside: 'circle(50%) border-box',
        paint: {
          borderRadius: '50%',
          background: 'radial-gradient(circle at 30% 28%, #a8ffda 0%, #2ab57d 52%, #0e523a 100%)',
        },
        ratio: 1,
        baseSize: 60,
        phase: 0.86,
      },
    ],
  },
] as const

function MovingShape({
  shape,
  clock,
}: {
  shape: (typeof COLUMNS)[number]['shapes'][number]
  clock: Value<number>
}) {
  const sizeAt = (p: number) => shape.baseSize * (0.84 + 0.22 * Math.sin(TAU * (2 * p + shape.phase)))
  const heightAt = (p: number) => sizeAt(p) * shape.ratio
  const topAt = (p: number) => 56 + 48 * Math.sin(TAU * (p + shape.phase))

  const motion: MotionStyle = {
    width: Values.interpolate(clock, SAMPLES, SAMPLES.map(sizeAt)),
    height: Values.interpolate(clock, SAMPLES, SAMPLES.map(heightAt)),
    marginTop: Values.interpolate(clock, SAMPLES, SAMPLES.map(topAt)),
  }

  const baseStyle = {
    float: shape.side,
    shapeOutside: shape.outside,
    shapeMargin: 12,
    marginBottom: 8,
    marginLeft: shape.side === 'right' ? 10 : 0,
    marginRight: shape.side === 'left' ? 10 : 0,
    width: sizeAt(0),
    height: heightAt(0),
    marginTop: topAt(0),
    ...shape.paint,
  } as const

  const svgKind = 'svg' in shape ? shape.svg : undefined

  return (
    <div style={baseStyle} motion={motion}>
      {svgKind === 'diamond' ? (
        <svg viewBox="0 0 100 100" style={{ width: '100%', height: '100%', display: 'block' }}>
          <defs>
            <linearGradient id="tm-diamond-grad" x1="0%" y1="0%" x2="100%" y2="100%">
              <stop offset="0%" stopColor="#8bfce2" />
              <stop offset="52%" stopColor="#1ea896" />
              <stop offset="100%" stopColor="#0c4b52" />
            </linearGradient>
          </defs>
          <polygon points="50,1 99,50 50,99 1,50" fill="url(#tm-diamond-grad)" />
        </svg>
      ) : svgKind === 'triangle' ? (
        <svg viewBox="0 0 100 100" style={{ width: '100%', height: '100%', display: 'block' }}>
          <defs>
            <linearGradient id="tm-tri-grad" x1="20%" y1="0%" x2="85%" y2="100%">
              <stop offset="0%" stopColor="#fff0a8" />
              <stop offset="54%" stopColor="#e4a92a" />
              <stop offset="100%" stopColor="#7a4c0a" />
            </linearGradient>
          </defs>
          <polygon points="50,2 99,98 1,98" fill="url(#tm-tri-grad)" />
        </svg>
      ) : null}
    </div>
  )
}

export function EditorialShapes() {
  const clock = useValue(0)

  useEffect(() => {
    let alive = true
    async function run() {
      while (alive) {
        clock.set(0)
        await clock.setSource(Values.timing(1, { duration: PERIOD_MS }))
      }
    }
    void run()
    return () => {
      alive = false
      clock.stopAnimation()
    }
  }, [clock])

  return (
    <div
      style={{
        marginTop: 14,
        marginBottom: 10,
        paddingTop: 20,
        paddingBottom: 22,
        paddingLeft: 22,
        paddingRight: 22,
        borderRadius: 16,
        borderWidth: 1,
        borderStyle: 'solid',
        borderColor: 'rgba(255, 255, 255, 0.10)',
        background: 'linear-gradient(165deg, rgba(255, 255, 255, 0.045) 0%, rgba(255, 255, 255, 0.014) 100%)',
      }}
    >
      <div
        style={{
          display: 'flex',
          flexDirection: 'row',
          alignItems: 'center',
          justifyContent: 'space-between',
          marginBottom: 10,
        }}
      >
        <span
          style={{
            fontSize: 10.5,
            fontWeight: '600',
            letterSpacing: 1.1,
            color: 'rgba(255, 255, 255, 0.48)',
          }}
        >
          NATIVE CSS SHAPES & MULTI-COLUMN REFLOW
        </span>
        <div style={{ display: 'flex', flexDirection: 'row', alignItems: 'center', gap: 6 }}>
          <div
            style={{
              width: 6,
              height: 6,
              borderRadius: 3,
              backgroundColor: '#34d399',
            }}
          />
          <span style={{ fontSize: 11, fontWeight: '500', color: 'rgba(255, 255, 255, 0.62)' }}>
            CoreText · 60 fps
          </span>
        </div>
      </div>

      <div
        style={{
          fontSize: 24,
          lineHeight: '29px',
          fontWeight: '700',
          letterSpacing: -0.6,
          color: '#f5f6f8',
          marginBottom: 16,
          paddingBottom: 14,
          borderWidth: 0,
          borderBottomWidth: 1,
          borderStyle: 'solid',
          borderBottomColor: 'rgba(255, 255, 255, 0.08)',
        }}
      >
        Editorial layout, wrapped live around moving geometry.
      </div>

      <div
        style={{
          display: 'flex',
          flexDirection: 'row',
          alignItems: 'flex-start',
          gap: 20,
          height: 396,
          overflow: 'hidden',
        }}
      >
        {COLUMNS.map((col, colIndex) => (
          <div
            key={col.kicker}
            style={{
              flex: 1,
              minWidth: 0,
              paddingLeft: colIndex > 0 ? 18 : 0,
              borderWidth: 0,
              borderLeftWidth: colIndex > 0 ? 1 : 0,
              borderStyle: 'solid',
              borderLeftColor: 'rgba(255, 255, 255, 0.07)',
            }}
          >
            <div
              style={{
                fontSize: 9.5,
                fontWeight: '600',
                letterSpacing: 0.9,
                color: 'rgba(255, 255, 255, 0.42)',
                marginBottom: 4,
              }}
            >
              {col.kicker}
            </div>
            <div
              style={{
                fontSize: 14.5,
                lineHeight: '19px',
                fontWeight: '600',
                color: '#eef0f4',
                marginBottom: 10,
              }}
            >
              {col.title}
            </div>
            <div style={{ display: 'flow-root' }}>
              {col.shapes.map((shape, idx) => (
                <MovingShape key={idx} shape={shape} clock={clock} />
              ))}
              {col.paragraphs.map((p, pIdx) => (
                <p
                  key={pIdx}
                  style={{
                    fontSize: 12.5,
                    lineHeight: '18.5px',
                    color: 'rgba(235, 238, 245, 0.78)',
                    marginTop: 0,
                    marginBottom: pIdx < col.paragraphs.length - 1 ? 9 : 0,
                  }}
                >
                  {p}
                </p>
              ))}
            </div>
          </div>
        ))}
      </div>
    </div>
  )
}
