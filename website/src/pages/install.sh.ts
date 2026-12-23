import installer from '../../../install.sh?raw';

export function GET() {
  return new Response(installer, { headers: { 'Content-Type': 'text/plain' } });
}
