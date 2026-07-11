import { useEffect, useMemo, useRef, useState } from 'react';
import { ArrowDown, StopCircle, X } from 'lucide-react';
import type { JobEvent, JobMeta } from '../types/api';

interface Props {
  open: boolean;
  jobs: JobMeta[];
  selectedJobId?: string;
  onSelect: (id: string) => void;
  onCancelJob: (id: string) => void;
  onClose: () => void;
  onRefreshJobs: () => Promise<void>;
}

const JOB_FIELD_SEPARATOR = ' \u00b7 ';

export function JobConsole({ open, jobs, selectedJobId, onSelect, onCancelJob, onClose, onRefreshJobs }: Props) {
  const [events, setEvents] = useState<JobEvent[]>([]);
  const [autoScroll, setAutoScroll] = useState(true);
  const outputRef = useRef<HTMLDivElement>(null);
  const selectedJob = useMemo(() => jobs.find((job) => job.id === selectedJobId), [jobs, selectedJobId]);
  const stopButtonClassName =
    selectedJob?.kind === 'logs'
      ? 'rounded p-2 text-white hover:bg-slate-800'
      : 'rounded p-2 text-rose-200 hover:bg-slate-800 hover:text-rose-100';

  useEffect(() => {
    if (!open || !selectedJobId) {
      setEvents([]);
      return;
    }
    setEvents([]);
    setAutoScroll(true);
    const source = new EventSource(`/api/jobs/${selectedJobId}/events?since=0`);
    source.addEventListener('line', (message) => {
      const event = JSON.parse((message as MessageEvent).data) as JobEvent;
      setEvents((current) => (current.some((item) => item.sequence === event.sequence) ? current : [...current, event]));
    });
    source.onerror = () => {
      void onRefreshJobs();
    };
    return () => source.close();
  }, [onRefreshJobs, open, selectedJobId]);

  useEffect(() => {
    if (!autoScroll) return;
    const output = outputRef.current;
    if (!output) return;
    output.scrollTop = output.scrollHeight;
  }, [autoScroll, events]);

  const handleOutputScroll = () => {
    const output = outputRef.current;
    if (!output) return;
    const distanceFromBottom = output.scrollHeight - output.scrollTop - output.clientHeight;
    setAutoScroll(distanceFromBottom < 8);
  };

  const jumpToBottom = () => {
    const output = outputRef.current;
    if (!output) return;
    output.scrollTop = output.scrollHeight;
    setAutoScroll(true);
  };

  if (!open) return null;

  return (
    <div className="fixed inset-0 z-30 flex items-center justify-center bg-slate-950/45 p-4">
      <section className="flex h-[76vh] w-full max-w-6xl flex-col overflow-hidden rounded border border-slate-800 bg-slate-950 text-slate-100 shadow-2xl">
        <div className="flex h-12 shrink-0 items-center justify-between gap-4 border-b border-slate-800 px-4">
          <div className="min-w-0">
            <h2 className="truncate text-sm font-semibold">{selectedJob ? jobTitle(selectedJob) : 'Tasks'}</h2>
            <p className="text-xs text-slate-400">{selectedJob ? jobSubtitle(selectedJob) : 'No task selected'}</p>
          </div>
          <div className="flex shrink-0 items-center gap-3">
            <span className={`flex items-center gap-1.5 text-[11px] font-medium ${autoScroll ? 'text-emerald-200' : 'text-amber-200'}`}>
              <span className={`h-1.5 w-1.5 rounded-full ${autoScroll ? 'bg-emerald-400' : 'bg-amber-400'}`} />
              {autoScroll ? 'Auto-scroll' : 'Scroll paused'}
            </span>
            {!autoScroll && (
              <button className="rounded p-2 text-slate-300 hover:bg-slate-800 hover:text-white" onClick={jumpToBottom} title="Jump to bottom">
                <ArrowDown size={18} />
              </button>
            )}
            {selectedJob?.status === 'running' && (
              <button className={stopButtonClassName} onClick={() => onCancelJob(selectedJob.id)} title={selectedJob.kind === 'logs' ? 'Stop logs' : 'Stop task'}>
                <StopCircle size={18} />
              </button>
            )}
            <button className="rounded p-2 text-slate-300 hover:bg-slate-800 hover:text-white" onClick={onClose} title="Close">
              <X size={18} />
            </button>
          </div>
        </div>
        <div className="flex min-h-0 flex-1">
          <div className="w-72 shrink-0 overflow-auto border-r border-slate-800">
            {jobs.map((job) => (
              <button
                key={job.id}
                onClick={() => onSelect(job.id)}
                className={`block w-full border-b border-slate-800 px-3 py-2 text-left text-xs ${
                  selectedJobId === job.id ? 'bg-slate-800' : 'hover:bg-slate-900'
                }`}
              >
                <span className="block truncate font-medium">{jobTitle(job)}</span>
                <span className="block text-slate-400">{jobSubtitle(job)}</span>
              </button>
            ))}
            {jobs.length === 0 && <p className="px-3 py-4 text-sm text-slate-400">No tasks yet.</p>}
          </div>
          <div className="min-w-0 flex-1">
            <div ref={outputRef} className="h-full overflow-auto p-3 font-mono text-xs leading-5" onScroll={handleOutputScroll}>
              {selectedJob ? (
                events.map((event) => (
                  <div key={event.sequence} className={event.stream === 'stderr' ? 'text-rose-200' : event.stream === 'system' ? 'text-cyan-200' : 'text-slate-100'}>
                    <span className="mr-2 text-slate-500">{String(event.sequence).padStart(4, '0')}</span>
                    {event.line}
                  </div>
                ))
              ) : (
                <p className="text-slate-400">Build, OTA, publish, and log output appears here.</p>
              )}
            </div>
          </div>
        </div>
      </section>
    </div>
  );
}

function jobTitle(job: JobMeta) {
  return `${labelJobKind(job.kind)}${JOB_FIELD_SEPARATOR}${job.devicePath}`;
}

function jobSubtitle(job: JobMeta) {
  return jobStatusLabel(job);
}

function labelJobKind(kind: JobMeta['kind']) {
  if (kind === 'ota') return 'OTA';
  return capitalize(kind);
}

function labelJobStatus(status: JobMeta['status']) {
  if (status === 'canceled') return 'Canceled';
  return capitalize(status);
}

function jobStatusLabel(job: JobMeta) {
  if (job.kind === 'logs' && job.status === 'canceled') return 'Stopped';
  return labelJobStatus(job.status);
}

function capitalize(value: string) {
  return value.charAt(0).toUpperCase() + value.slice(1);
}
