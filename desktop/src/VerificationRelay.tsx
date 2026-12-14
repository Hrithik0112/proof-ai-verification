import { relay } from '@lucasmarkes/hairline';
import { useEffect, useRef } from 'react';

export function VerificationRelay() {
  const element = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (!element.current) return;
    const figure = relay(element.current, { theme: 'dark', intensity: 0.6 });
    return () => figure.destroy();
  }, []);

  return <div className="relay" aria-hidden="true" ref={element}/>;
}
