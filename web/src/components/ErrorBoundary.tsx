// React error boundary that reports caught render errors to the
// client logger. Class component because function components cannot
// catch render errors.
import { Component } from "react";
import type { ErrorInfo, ReactNode } from "react";
import { reportError } from "../lib/logger";

interface Props {
  children: ReactNode;
  fallback?: ReactNode;
}

interface State {
  hasError: boolean;
}

export class ErrorBoundary extends Component<Props, State> {
  state: State = { hasError: false };

  static getDerivedStateFromError(): State {
    return { hasError: true };
  }

  componentDidCatch(error: Error, info: ErrorInfo): void {
    reportError(error, {
      componentStack: info.componentStack ?? undefined,
      target: "react.errorboundary",
    });
  }

  handleReset = (): void => {
    this.setState({ hasError: false });
  };

  handleReload = (): void => {
    window.location.reload();
  };

  render(): ReactNode {
    if (this.state.hasError) {
      return (
        this.props.fallback ?? (
          <div className="p-6 max-w-md mx-auto text-text-primary space-y-3" role="alert">
            <h2 className="text-base font-semibold">Something went wrong</h2>
            <p className="text-sm text-text-muted">The error has been reported. Reload the page to retry.</p>
            <div className="flex items-center gap-2 pt-1">
              <button
                type="button"
                onClick={this.handleReload}
                className="px-3 py-1.5 text-xs font-medium rounded-md bg-brand-600 text-white hover:bg-brand-500 cursor-pointer"
              >
                Reload
              </button>
              <button
                type="button"
                onClick={this.handleReset}
                className="px-3 py-1.5 text-xs font-medium rounded-md bg-surface-800 border border-surface-700 text-text-secondary hover:bg-surface-700 cursor-pointer"
              >
                Try again
              </button>
            </div>
          </div>
        )
      );
    }
    return this.props.children;
  }
}
