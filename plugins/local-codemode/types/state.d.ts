// What the plugin keeps with a conversation. Claude Code reads this through `types` in plugin.json.
// True when the conversation got its own tools back, so they stay shown.
export type LocalCodemodeIsDirect = boolean

declare module 'claude-code' {
  interface PluginState {
    'local-codemode': { isDirect: LocalCodemodeIsDirect }
  }
}
