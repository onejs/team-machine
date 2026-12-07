import iosPhone3dImg from './hero/ios-phone-3d.webp?url'
import iphoneDuoImg from './hero/iphone-duo.webp?url'
import macGlassBgImg from './hero/mac-glass-bg.webp?url'
import neutralImg from './hero/ade-neutral.webp?url'

export function AdeHeroShowcase() {
  return (
    <div className="ade-stage-band">
      <div className="ade-stage-stack">
        <div className="ade-mac-layer" aria-hidden="true">
          <img
            src={macGlassBgImg}
            alt=""
            width={1280}
            height={860}
            className="ade-mac-img"
            decoding="async"
            fetchPriority="high"
          />
        </div>

        <div className="ade-stage-frame">
          <img
            src={neutralImg}
            alt="Team Machine desktop app in Split View"
            width={1440}
            height={860}
            className="ade-stage-img"
            decoding="async"
            fetchPriority="high"
          />
        </div>

        <div className="ade-duo-layer" aria-hidden="true">
          <img
            src={iphoneDuoImg}
            alt=""
            width={1110}
            height={1530}
            className="ade-duo-img"
            decoding="async"
          />
        </div>

        <div className="ade-ios-layer" aria-hidden="true">
          <img
            src={iosPhone3dImg}
            alt=""
            width={994}
            height={1600}
            className="ade-ios-img"
            decoding="async"
            fetchPriority="high"
          />
        </div>
      </div>
    </div>
  )
}
