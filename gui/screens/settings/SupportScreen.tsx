import { One, style, systemColor, type SFSymbolName } from 'one'
import { useEffect, useState } from 'react'
import { usePerksUnlocked } from '~/features/tm/support/supportState'
import { useSupport } from '~/features/tm/support/supportStore'
import { column, fill } from '~/interface/layout'
import { openExternalUrl } from '~/interface/platform/siteActions'
import { appSkins, setAppSkinId, setPreviewSkin, useAppSkinId, type AppSkinId } from '~/interface/skins/skinPref'
import stack from '~/assets/support/stack.webp?url'
import { SettingsScreenChrome, isMacSettings } from './SettingsScreenChrome'
import {
  ChoiceRow,
  InfoRow,
  PressRow,
  Row,
  Section,
  SettingsIconBadge,
  settingsError,
  settingsNote,
} from './SettingsScreenRows'

const TERMS_URL = 'https://www.apple.com/legal/internet-services/itunes/dev/stdeula/'
const PRIVACY_URL = 'https://teammachine.sh/privacy'

type Perk = { symbol: SFSymbolName; color: string; title: string; detail: string }

const PERKS: readonly Perk[] = [
  { symbol: 'paintpalette.fill', color: '#AF52DE', title: 'All skins', detail: 'Hardware, Retro Timeline and Y2K. Try them below.' },
  { symbol: 'app.badge.fill', color: '#5E5CE6', title: 'App icons', detail: 'The logo on white, stone or graphite.' },
  { symbol: 'star.fill', color: '#FFCC00', title: 'Supporter badge', detail: 'A mark in Settings and on your reports.' },
  { symbol: 'flag.fill', color: '#FF9F0A', title: 'Priority reports', detail: 'Your bug reports reach me first.' },
]

const SKINS: readonly { id: AppSkinId; title: string }[] = [
  { id: 'system', title: 'System' },
  ...appSkins,
]

export function SupportScreen() {
  const { product, entitlement, error, busy, purchase, restore } = useSupport()
  const perksUnlocked = usePerksUnlocked()
  const skinId = useAppSkinId()
  const active = !!entitlement?.active

  // non-supporters preview a skin across tabs until relaunch; supporters persist it.
  const chooseSkin = (id: AppSkinId) => (perksUnlocked ? setAppSkinId(id) : setPreviewSkin(id === 'system' ? null : id))

  return (
    <div {...screen} data-testid="support-screen">
      <SettingsScreenChrome detailTitle="Support">
        <div {...hero}>
          <img {...heroImage} src={stack} alt="Team Machine on Mac and iPhone" />
          <div {...heroCopy}>
            <span {...heroTitle}>{active ? 'Thank you' : 'Support my work'}</span>
            <span {...heroLead}>
              {active ? 'You are backing Team Machine.' : 'Team Machine is free and open source.'}
            </span>
          </div>
        </div>

        <Section testID="support-perks">
          {PERKS.map((perk) => (
            <Row key={perk.title}>
              <SettingsIconBadge systemName={perk.symbol} color={perk.color} />
              <div {...perkCopy}>
                <span {...perkTitle}>{perk.title}</span>
                <span {...settingsNote}>{perk.detail}</span>
              </div>
            </Row>
          ))}
        </Section>

        <Section
          testID="support-skins"
          title="Skins"
          footer={perksUnlocked ? undefined : 'Preview stays active until you reopen the app.'}
        >
          {SKINS.map((skin) => (
            <ChoiceRow
              key={skin.id}
              testID={`support-skin-${skin.id}`}
              title={skin.title}
              selected={skinId === skin.id}
              onPress={() => chooseSkin(skin.id)}
            />
          ))}
        </Section>

        {perksUnlocked ? <AppIconChoices /> : null}

        <Section
          testID="support-plan"
          footer={
            active
              ? 'Manage or cancel the subscription in your App Store account settings.'
              : `${product ? `${product.displayPrice} a year. ` : ''}Renews automatically until you cancel in your App Store account settings at least 24 hours before the renewal date. Team Machine stays free either way.`
          }
        >
          {active ? (
            <InfoRow
              testID="support-status"
              label="Supporter"
              value={entitlement.expiresAt ? `Renews ${new Date(entitlement.expiresAt).toLocaleDateString()}` : 'Active'}
            />
          ) : (
            <PressRow
              testID="support-subscribe"
              label={product ? `Support for ${product.displayPrice} a Year` : 'Support'}
              disabled={!product || busy}
              onPress={purchase}
            />
          )}
          <PressRow testID="support-restore" label="Restore Purchases" disabled={busy} onPress={restore} />
        </Section>

        {error ? (
          <Row>
            <span {...settingsError} data-testid="support-error">{error}</span>
          </Row>
        ) : null}

        <Section>
          <PressRow testID="support-terms" label="Terms of Use" onPress={() => void openExternalUrl(TERMS_URL)} />
          <PressRow testID="support-privacy" label="Privacy Policy" onPress={() => void openExternalUrl(PRIVACY_URL)} />
        </Section>
      </SettingsScreenChrome>
    </div>
  )
}


function AppIconChoices() {
  const icons = One.AppIcon.list()
  const [current, setCurrent] = useState<string | undefined>()
  useEffect(() => {
    void One.AppIcon.getCurrentName().then(setCurrent)
  }, [])
  if (icons.length < 2) return null
  return (
    <Section testID="support-app-icons" title="App icon">
      {icons.map(({ name }) => (
        <ChoiceRow
          key={name ?? 'primary'}
          testID={`support-icon-${name ?? 'primary'}`}
          title={name ?? 'Black'}
          selected={current === name}
          onPress={() => void One.AppIcon.setIcon(name).then(() => setCurrent(name))}
        />
      ))}
    </Section>
  )
}

const ios = process.env.VXRN_PLATFORM === 'ios'
const label = ios || isMacSettings ? systemColor.label : 'var(--color12)'
const secondary = ios || isMacSettings ? systemColor.secondaryLabel : 'var(--color10)'

const screen = style(column, fill, { backgroundColor: isMacSettings ? 'transparent' : 'var(--color1)' })
const hero = style(column, { gap: 18, paddingTop: 4 })
const heroImage = style({
  display: 'block',
  width: '100%',
  aspectRatio: 1206 / 910,
  borderRadius: isMacSettings ? 10 : 22,
  backgroundColor: '#0b0c0e',
  objectFit: 'cover',
})
const heroCopy = style(column, { gap: 6, paddingInline: isMacSettings ? 0 : 4 })
const heroTitle = style({
  fontSize: isMacSettings ? 22 : 28,
  lineHeight: isMacSettings ? '28px' : '34px',
  fontWeight: '700',
  letterSpacing: '-0.02em',
  color: label,
})
const heroLead = style({
  fontSize: isMacSettings ? 13 : 17,
  lineHeight: isMacSettings ? '18px' : '22px',
  color: secondary,
})
const perkCopy = style(column, fill, { gap: 2 })
const perkTitle = style({
  fontSize: isMacSettings ? 13 : 17,
  lineHeight: isMacSettings ? '17px' : '22px',
  fontWeight: isMacSettings ? '500' : '400',
  color: label,
})
