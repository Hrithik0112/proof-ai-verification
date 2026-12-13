import { X } from 'lucide-react';
import { useEffect, useState } from 'react';
import type { ReactNode } from 'react';

export function Title({ title, description, action }: { title: string; description: string; action?: ReactNode }) {
  return <div className="page-heading"><div><h1>{title}</h1><p>{description}</p></div>{action}</div>;
}

export function CardTitle({ icon, title, detail, action }: { icon: ReactNode; title: string; detail?: string; action?: ReactNode }) {
  return <div className="card-title">
    <span className="card-icon">{icon}</span>
    <h2>{title}</h2>
    {detail && <span className="card-detail" title={detail}>{detail}</span>}
    {action && <div className="card-action">{action}</div>}
  </div>;
}

export function Modal({ title, close, children }: { title: string; close: () => void; children: ReactNode }) {
  const [dialog, setDialog] = useState<HTMLDialogElement | null>(null);
  useEffect(() => { if (dialog && !dialog.open) dialog.showModal(); }, [dialog]);
  return <dialog ref={setDialog} onCancel={event => { event.preventDefault(); close(); }} aria-label={title}><div className="modal-title"><h2>{title}</h2><button className="icon-button" onClick={close} aria-label="Close dialog"><X size={20}/></button></div>{children}</dialog>;
}
