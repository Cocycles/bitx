// A page that throws shows its error in place; the rest of the app keeps working. Resets on navigation.
import { Component, type ReactNode } from 'react';

export class ErrorBoundary extends Component<{ children: ReactNode; resetKey: string }, { error?: Error; key: string }> {
  state: { error?: Error; key: string } = { key: this.props.resetKey };
  static getDerivedStateFromError(error: Error) {
    return { error };
  }
  static getDerivedStateFromProps(props: { resetKey: string }, state: { error?: Error; key: string }) {
    return props.resetKey !== state.key ? { error: undefined, key: props.resetKey } : null;
  }
  render() {
    if (!this.state.error) return this.props.children;
    return (
      <div className="page">
        <h2>This page failed to render</h2>
        <pre className="term">{String(this.state.error.stack ?? this.state.error)}</pre>
      </div>
    );
  }
}
