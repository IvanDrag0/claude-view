import { cn } from '../../lib/utils'

interface SettingsSectionProps {
  icon: React.ReactNode
  title: string
  children: React.ReactNode
  className?: string
}

export function SettingsSection({ icon, title, children, className }: SettingsSectionProps) {
  return (
    <div
      className={cn(
        'bg-white dark:bg-gray-900 rounded-lg border border-gray-200 dark:border-gray-700',
        className,
      )}
    >
      <div className="px-5 pt-4 pb-1.5">
        <div className="flex items-center gap-2">
          <span className="text-gray-400 dark:text-gray-500">{icon}</span>
          <h2 className="text-xs font-medium text-gray-400 dark:text-gray-500 uppercase tracking-wider">
            {title}
          </h2>
        </div>
      </div>
      <div className="px-5 pb-5 pt-1">{children}</div>
    </div>
  )
}
