// Stands in for '@tauri-apps/api/event' in the demo build: nothing is ever emitted.
export async function listen<T>(_event: string, _handler: (event: { payload: T }) => void): Promise<() => void> {
  return () => {};
}
