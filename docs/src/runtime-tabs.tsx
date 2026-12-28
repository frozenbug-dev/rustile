import { Tab, Tabs } from 'fumadocs-ui/components/tabs'
import type { ReactNode } from 'react'

export { Tab }

export function RuntimeTabs({ children }: { children: ReactNode }) {
  return (
    <Tabs items={['CLI', 'Docker']} defaultIndex={1} groupId="rustile-runtime" persist>
      {children}
    </Tabs>
  )
}
